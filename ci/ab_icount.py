#!/usr/bin/env python3
"""Count instructions and branches across `iradix` workloads under Callgrind.

Stages `head`'s `ci/icount/` crate into disposable per-side harness directories
(leaving both `base` and `head` checkouts untouched), builds both sides in
release with target-scoped `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`
(`-C symbol-mangling-version=v0`), verifies functional checksums with `--check`,
runs `valgrind --tool=callgrind --branch-sim=yes --collect-jumps=yes
--dump-instr=yes` at `n`, `2n`, and `3n` (default `n = 40`), verifies
monotonicity and linearity on `Ir`, `Bc`, `Bct`, and `Jmp`, and emits a
Markdown delta table (`Ir`, `Bc`, `Bcm`, plus collapsible `Bi`, `Bim`, `Bct`,
`Jmp`) and optional JSON artifact.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any

REQUIRED_EVENTS = ("Ir", "Bc", "Bcm", "Bi", "Bim")
JUMP_EVENTS = ("Bct", "Jmp")
OUTPUT_METRICS = REQUIRED_EVENTS + JUMP_EVENTS
STRICT_POSITIVE_LINEAR = ("Ir", "Bc", "Bct")
NONNEG_LINEAR = ("Jmp",)
DEFAULT_LINEARITY_TOLERANCE = 0.01
MIN_JMP_ABS_SLACK = 10
HOST_OPTIONS = (
    ["--sim-hints=fallback-llsc"]
    if platform.machine() in ("aarch64", "arm64")
    else []
)


def die(message: str) -> None:
    print(f"ab_icount error: {message}", file=sys.stderr)
    sys.exit(1)


def parse_callgrind_totals(path: str, require_jumps: bool = True) -> dict[str, int]:
    """Read `events:`, `totals:`, and `jcnd=`/`jump=` totals of one callgrind file."""
    events: list[str] | None = None
    totals_lines: list[list[int]] = []
    bct = 0
    jmp = 0
    jcnd_lines = 0

    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            if line.startswith("events:"):
                if events is not None:
                    raise ValueError(f"`{path}` has more than one `events:` line")
                events = line.split(":", 1)[1].split()
            elif line.startswith("totals:"):
                try:
                    values = [int(tok) for tok in line.split(":", 1)[1].split()]
                except ValueError as err:
                    raise ValueError(
                        f"non-integer token in `totals:` of `{path}`: {err}"
                    ) from err
                totals_lines.append(values)
            elif line.startswith("jcnd="):
                payload = line[5:].split()
                if not payload or "/" not in payload[0]:
                    raise ValueError(
                        f"malformed `jcnd=` line in `{path}`: {line.rstrip()}"
                    )
                taken_s, exec_s = payload[0].split("/", 1)
                try:
                    taken = int(taken_s)
                    executed = int(exec_s)
                except ValueError as err:
                    raise ValueError(
                        f"non-integer count in `jcnd=` line of `{path}`: {line.rstrip()}"
                    ) from err
                if taken < 0 or executed < 0:
                    raise ValueError(
                        f"negative count in `jcnd=` line of `{path}`: {line.rstrip()}"
                    )
                if taken > executed:
                    raise ValueError(
                        f"impossible `jcnd=` count (taken > executed) in `{path}`: "
                        f"{line.rstrip()}"
                    )
                bct += taken
                jcnd_lines += 1
            elif line.startswith("jump="):
                payload = line[5:].split()
                if not payload:
                    raise ValueError(
                        f"malformed `jump=` line in `{path}`: {line.rstrip()}"
                    )
                try:
                    count = int(payload[0])
                except ValueError as err:
                    raise ValueError(
                        f"non-integer count in `jump=` line of `{path}`: {line.rstrip()}"
                    ) from err
                if count < 0:
                    raise ValueError(
                        f"negative count in `jump=` line of `{path}`: {line.rstrip()}"
                    )
                jmp += count

    if events is None:
        raise ValueError(f"`{path}` has no `events:` line")
    if len(set(events)) != len(events):
        raise ValueError(
            f"`{path}` `events:` contains duplicate event names: {' '.join(events)}"
        )
    missing_events = [ev for ev in REQUIRED_EVENTS if ev not in events]
    if missing_events:
        raise ValueError(
            f"`{path}` `events:` is missing required branch/instruction event(s): "
            f"{', '.join(missing_events)} (got: {' '.join(events)})"
        )
    if len(totals_lines) != 1:
        raise ValueError(
            f"`{path}` has {len(totals_lines)} `totals:` lines, expected 1"
        )
    if require_jumps and jcnd_lines == 0:
        raise ValueError(f"`{path}` has no `jcnd=` lines (jumps were requested)")
    vals = totals_lines[0]
    if not vals:
        raise ValueError(f"`{path}` has an empty `totals:` line")
    if any(v < 0 for v in vals):
        raise ValueError(f"`{path}` `totals:` contains a negative count: {vals}")
    if len(vals) > len(events):
        raise ValueError(
            f"`{path}` `totals:` has {len(vals)} numbers for {len(events)} events"
        )
    padded = vals + [0] * (len(events) - len(vals))
    out = dict(zip(events, padded))
    if out["Bcm"] > out["Bc"]:
        raise ValueError(
            f"`{path}` has Bcm ({out['Bcm']}) > Bc ({out['Bc']})"
        )
    if out["Bim"] > out["Bi"]:
        raise ValueError(
            f"`{path}` has Bim ({out['Bim']}) > Bi ({out['Bi']})"
        )
    out["Bct"] = bct
    out["Jmp"] = jmp
    return out


def compute_per_iter(
    side: str,
    row: str,
    base_n: int,
    totals_by_n: dict[int, dict[str, int]],
    tolerance: float = DEFAULT_LINEARITY_TOLERANCE,
) -> dict[str, float]:
    """Verify monotonicity and `Ir`/`Bc`/`Bct`/`Jmp` linearity, returning per-iter counts."""
    t1 = totals_by_n[base_n]
    t2 = totals_by_n[2 * base_n]
    t3 = totals_by_n[3 * base_n]

    for ev in OUTPUT_METRICS:
        if t2[ev] < t1[ev] or t3[ev] < t2[ev]:
            raise ValueError(
                f"non-monotonic {ev} totals for `{side}` `{row}`: "
                f"{ev}({base_n})={t1[ev]}, {ev}({2 * base_n})={t2[ev]}, "
                f"{ev}({3 * base_n})={t3[ev]}"
            )

    for metric in STRICT_POSITIVE_LINEAR:
        d1 = t2[metric] - t1[metric]
        d2 = t3[metric] - t2[metric]
        if d1 <= 0 or d2 <= 0:
            raise ValueError(
                f"non-positive {metric} growth for `{side}` `{row}`: "
                f"{metric}({2 * base_n})-{metric}({base_n})={d1}, "
                f"{metric}({3 * base_n})-{metric}({2 * base_n})={d2}"
            )
        mean_d = 0.5 * (d1 + d2)
        rel_diff = abs(d2 - d1) / mean_d
        if rel_diff > tolerance:
            raise ValueError(
                f"non-linear {metric} for `{side}` `{row}`: "
                f"{metric}({2 * base_n})-{metric}({base_n})={d1}, "
                f"{metric}({3 * base_n})-{metric}({2 * base_n})={d2} "
                f"({rel_diff:.4%} > {tolerance:.2%})"
            )

    for metric in NONNEG_LINEAR:
        d1 = t2[metric] - t1[metric]
        d2 = t3[metric] - t2[metric]
        if d1 < 0 or d2 < 0:
            raise ValueError(
                f"negative {metric} growth for `{side}` `{row}`: "
                f"{metric}({2 * base_n})-{metric}({base_n})={d1}, "
                f"{metric}({3 * base_n})-{metric}({2 * base_n})={d2}"
            )
        if d1 == 0 and d2 == 0:
            continue
        mean_d = 0.5 * (d1 + d2)
        if abs(d2 - d1) <= MIN_JMP_ABS_SLACK:
            continue
        if d1 == 0 or d2 == 0:
            raise ValueError(
                f"non-linear {metric} for `{side}` `{row}`: "
                f"{metric}({2 * base_n})-{metric}({base_n})={d1}, "
                f"{metric}({3 * base_n})-{metric}({2 * base_n})={d2}"
            )
        rel_diff = abs(d2 - d1) / mean_d
        if rel_diff > tolerance:
            raise ValueError(
                f"non-linear {metric} for `{side}` `{row}`: "
                f"{metric}({2 * base_n})-{metric}({base_n})={d1}, "
                f"{metric}({3 * base_n})-{metric}({2 * base_n})={d2} "
                f"({rel_diff:.4%} > {tolerance:.2%})"
            )

    span = float(2 * base_n)
    return {ev: (t3[ev] - t1[ev]) / span for ev in OUTPUT_METRICS}


def detect_host_triple() -> str:
    proc = subprocess.run(["rustc", "-vV"], capture_output=True, text=True)
    if proc.returncode != 0:
        die(f"`rustc -vV` failed ({proc.returncode}): {proc.stderr.strip()}")
    for line in proc.stdout.splitlines():
        if line.startswith("host:"):
            return line.split(":", 1)[1].strip()
    die("could not find `host:` line in `rustc -vV` output")
    raise AssertionError("unreachable")


def stage_icount(head_tree: str, target_crate_tree: str, dst_dir: str) -> str:
    """Copy `head_tree/ci/icount/` into fresh `dst_dir` pointing `iradix` at `target_crate_tree`.

    Never mutates `head_tree` or `target_crate_tree`.
    """
    src = os.path.join(head_tree, "ci", "icount")
    if not os.path.isdir(src):
        die(f"head icount crate not found at `{src}`")
    if os.path.exists(dst_dir):
        die(f"staging directory already exists: `{dst_dir}`")
    shutil.copytree(
        src,
        dst_dir,
        ignore=shutil.ignore_patterns("target", "Cargo.lock"),
    )
    manifest = os.path.join(dst_dir, "Cargo.toml")
    try:
        with open(manifest, encoding="utf-8") as handle:
            content = handle.read()
    except OSError as err:
        die(f"cannot read staged manifest `{manifest}`: {err}")

    abs_crate = os.path.abspath(target_crate_tree)
    replacement = f"iradix = {{ path = {json.dumps(abs_crate)} }}"
    updated, count = re.subn(
        r'(?m)^iradix\s*=\s*\{\s*path\s*=\s*"[^"]*"\s*\}\s*$',
        lambda _: replacement,
        content,
    )
    if count != 1:
        die(
            f"expected exactly 1 `iradix = {{ path = ... }}` line in `{manifest}`, "
            f"found {count}"
        )
    with open(manifest, "w", encoding="utf-8") as handle:
        handle.write(updated)
    return manifest


def build_side(
    manifest: str,
    target_dir: str,
    host_triple: str,
    rustflags: str | None,
) -> str:
    """Build `iradix-icount` in release with target-scoped rustflags."""
    cmd = [
        "cargo",
        "build",
        "--release",
        "--target",
        host_triple,
        "--manifest-path",
        manifest,
    ]

    triple_var = (
        "CARGO_TARGET_"
        + host_triple.upper().replace("-", "_")
        + "_RUSTFLAGS"
    )
    existing = os.environ.get(triple_var, "") if rustflags is None else rustflags
    parts = [p for p in (existing.strip(), "-C symbol-mangling-version=v0") if p]
    if "symbol-mangling-version=" in existing:
        scoped_flags = existing.strip()
    else:
        scoped_flags = " ".join(parts)

    env = dict(os.environ)
    env.pop("RUSTFLAGS", None)
    env["CARGO_TARGET_DIR"] = target_dir
    env[triple_var] = scoped_flags

    proc = subprocess.run(cmd, env=env, text=True)
    if proc.returncode != 0:
        die(f"`{' '.join(cmd)}` failed with exit code {proc.returncode}")

    exe_name = "iradix-icount.exe" if os.name == "nt" else "iradix-icount"
    exe = os.path.join(target_dir, host_triple, "release", exe_name)
    if not os.path.isfile(exe):
        die(f"expected built binary at `{exe}`, but it does not exist")
    return exe


def check_binary(binary: str, side: str) -> None:
    proc = subprocess.run([binary, "--check"], capture_output=True, text=True)
    if proc.returncode != 0:
        die(
            f"`{side}` `--check` failed ({proc.returncode}): "
            f"{(proc.stderr or proc.stdout).strip()}"
        )


def list_rows(binary: str, side: str) -> list[str]:
    proc = subprocess.run([binary, "--list"], capture_output=True, text=True)
    if proc.returncode != 0:
        die(f"`{side}` `--list` failed ({proc.returncode}): {proc.stderr.strip()}")
    rows = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    if not rows:
        die(f"`{side}` `--list` returned no rows")
    return rows


def run_callgrind_row(
    side: str,
    binary: str,
    row: str,
    row_idx: int,
    base_n: int,
    cg_dir: str,
    tolerance: float,
) -> dict[str, float]:
    width = max(4, len(str(3 * base_n)))
    totals_by_n: dict[int, dict[str, int]] = {}
    for mult in (1, 2, 3):
        n = mult * base_n
        n_str = f"{n:0{width}d}"
        # Keep side tag, row index and iteration digits fixed-width so argv
        # and output-path lengths match across every run.
        out_path = os.path.join(cg_dir, f"cg_{side}_{row_idx:02d}_{n_str}.out")
        cmd = [
            "valgrind",
            "--tool=callgrind",
            "--branch-sim=yes",
            "--collect-jumps=yes",
            "--dump-instr=yes",
            f"--callgrind-out-file={out_path}",
            *HOST_OPTIONS,
            binary,
            "--only",
            row,
            "--iterations",
            n_str,
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode != 0:
            die(
                f"valgrind callgrind failed for `{side}` `{row}` n={n} "
                f"(exit {proc.returncode}):\n{proc.stderr.strip()}"
            )
        try:
            totals_by_n[n] = parse_callgrind_totals(out_path)
        except ValueError as err:
            die(str(err))

    try:
        return compute_per_iter(side, row, base_n, totals_by_n, tolerance=tolerance)
    except ValueError as err:
        die(str(err))
    raise AssertionError("unreachable")


def format_report(
    rows: list[str],
    results: dict[str, dict[str, dict[str, float]]],
    base_n: int,
    tolerance: float,
    base_rev: str | None = None,
    head_rev: str | None = None,
) -> tuple[str, dict[str, Any]]:
    ir_ratios = [results["head"][r]["Ir"] / results["base"][r]["Ir"] for r in rows]
    geomean_ir = math.exp(sum(math.log(x) for x in ir_ratios) / len(ir_ratios))

    lines = ["## Callgrind instruction & branch counts (per iteration)", ""]
    if base_rev or head_rev:
        lines.append(f"- base `{base_rev or 'unknown'}`, head `{head_rev or 'unknown'}`")
    lines.append(
        f"- iterations: `{base_n}`, `{2 * base_n}`, `{3 * base_n}` "
        f"(linearity tolerance: `{tolerance:.1%}` on `Ir`, `Bc`, `Bct`, `Jmp`)"
    )
    lines.append(
        f"- {len(rows)} workloads; geometric mean `head Ir / base Ir`: `{geomean_ir:.4f}`"
    )
    lines.append(
        "- events: `Ir` (instructions), `Bc` (conditional branches), "
        "`Bcm` (conditional mispredicts), plus `Bi`, `Bim`, `Bct`, `Jmp`"
    )
    lines += [
        "",
        "| workload | base Ir | head Ir | dIr | dIr % | "
        "base Bc | head Bc | dBc | base Bcm | head Bcm | dBcm |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]

    json_rows: list[dict[str, Any]] = []
    for row in rows:
        b = results["base"][row]
        h = results["head"][row]
        dir_val = h["Ir"] - b["Ir"]
        dir_pct = (dir_val / b["Ir"]) * 100.0
        lines.append(
            f"| `{row}` | {b['Ir']:,.1f} | {h['Ir']:,.1f} | {dir_val:+,.1f} | "
            f"{dir_pct:+.2f}% | {b['Bc']:,.1f} | {h['Bc']:,.1f} | "
            f"{h['Bc'] - b['Bc']:+,.1f} | {b['Bcm']:,.1f} | {h['Bcm']:,.1f} | "
            f"{h['Bcm'] - b['Bcm']:+,.1f} |"
        )
        json_rows.append(
            {
                "workload": row,
                "base": {ev: b[ev] for ev in OUTPUT_METRICS},
                "head": {ev: h[ev] for ev in OUTPUT_METRICS},
                "delta": {ev: h[ev] - b[ev] for ev in OUTPUT_METRICS},
                "ir_ratio": h["Ir"] / b["Ir"],
                "ir_delta_pct": dir_pct,
            }
        )

    lines += [
        "",
        "<details>",
        "<summary>Indirect branches and jump counts (Bi, Bim, Bct, Jmp)</summary>",
        "",
        "| workload | base Bi | head Bi | dBi | base Bim | head Bim | dBim | "
        "base Bct | head Bct | dBct | base Jmp | head Jmp | dJmp |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for row in rows:
        b = results["base"][row]
        h = results["head"][row]
        cells = [f"`{row}`"]
        for ev in ("Bi", "Bim", "Bct", "Jmp"):
            cells.extend([f"{b[ev]:,.1f}", f"{h[ev]:,.1f}", f"{h[ev] - b[ev]:+,.1f}"])
        lines.append("| " + " | ".join(cells) + " |")
    lines += ["", "</details>", ""]

    payload: dict[str, Any] = {
        "base_rev": base_rev,
        "head_rev": head_rev,
        "base_n": base_n,
        "linearity_tolerance": tolerance,
        "summary": {
            "count": len(rows),
            "geomean_ir_ratio": geomean_ir,
        },
        "rows": json_rows,
    }
    return "\n".join(lines), payload


def git_rev_parse(tree: str, rev: str) -> str:
    proc = subprocess.run(
        ["git", "-C", tree, "rev-parse", "--verify", f"{rev}^{{commit}}"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        die(f"cannot resolve revision `{rev}` in `{tree}`: {proc.stderr.strip()}")
    return proc.stdout.strip()


def run_ab_icount(
    base_tree: str | None,
    base_rev: str | None,
    head_tree: str,
    work_dir: str,
    rustflags: str | None,
    base_n: int,
    tolerance: float,
) -> tuple[str, dict[str, Any]]:
    if not shutil.which("valgrind"):
        die("`valgrind` is not on PATH; install it before running `ci/ab_icount.py`")

    work_dir = os.path.abspath(work_dir)
    head_tree = os.path.abspath(head_tree)
    if base_tree is not None:
        base_tree = os.path.abspath(base_tree)

    os.makedirs(work_dir, exist_ok=True)
    run_stage = tempfile.mkdtemp(prefix="run-", dir=work_dir)
    cg_dir = os.path.join(run_stage, "callgrind")
    os.makedirs(cg_dir, exist_ok=True)

    wt_parent: str | None = None
    created_worktree: str | None = None
    wt_created = False
    resolved_base_rev = base_rev
    resolved_head_rev: str | None = None
    try:
        proc = subprocess.run(
            ["git", "-C", head_tree, "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
        )
        if proc.returncode == 0:
            resolved_head_rev = proc.stdout.strip()

        if base_tree is None:
            assert base_rev is not None
            resolved_base_rev = git_rev_parse(head_tree, base_rev)
            wt_parent = tempfile.mkdtemp(prefix="base-wt-", dir=run_stage)
            created_worktree = os.path.join(wt_parent, "base")
            proc = subprocess.run(
                [
                    "git",
                    "-C",
                    head_tree,
                    "worktree",
                    "add",
                    "--detach",
                    created_worktree,
                    resolved_base_rev,
                ],
                capture_output=True,
                text=True,
            )
            if proc.returncode != 0:
                die(f"git worktree add failed: {proc.stderr.strip()}")
            wt_created = True
            base_tree = created_worktree
        else:
            proc = subprocess.run(
                ["git", "-C", base_tree, "rev-parse", "HEAD"],
                capture_output=True,
                text=True,
            )
            if proc.returncode == 0:
                resolved_base_rev = proc.stdout.strip()

        host_triple = detect_host_triple()
        # Keep harness-base/harness-head and target-base/target-head identical lengths.
        base_manifest = stage_icount(
            head_tree, base_tree, os.path.join(run_stage, "harness-base")
        )
        head_manifest = stage_icount(
            head_tree, head_tree, os.path.join(run_stage, "harness-head")
        )
        base_bin = build_side(
            base_manifest, os.path.join(run_stage, "target-base"), host_triple, rustflags
        )
        head_bin = build_side(
            head_manifest, os.path.join(run_stage, "target-head"), host_triple, rustflags
        )

        check_binary(base_bin, "base")
        check_binary(head_bin, "head")

        base_rows = list_rows(base_bin, "base")
        head_rows = list_rows(head_bin, "head")
        if base_rows != head_rows:
            die(f"base and head listed different rows: {base_rows} vs {head_rows}")

        results: dict[str, dict[str, dict[str, float]]] = {"base": {}, "head": {}}
        for idx, row in enumerate(head_rows):
            for side, binary in (("base", base_bin), ("head", head_bin)):
                results[side][row] = run_callgrind_row(
                    side, binary, row, idx, base_n, cg_dir, tolerance
                )

        return format_report(
            head_rows,
            results,
            base_n,
            tolerance,
            base_rev=resolved_base_rev,
            head_rev=resolved_head_rev,
        )
    finally:
        if wt_created and created_worktree is not None:
            subprocess.run(
                ["git", "-C", head_tree, "worktree", "remove", "--force", created_worktree],
                capture_output=True,
                text=True,
            )
        if wt_parent is not None and os.path.isdir(wt_parent):
            try:
                os.rmdir(wt_parent)
            except OSError:
                pass


def selftest() -> int:
    """Test synthetic callgrind files for valid parsing, JSON output, and refusals."""
    failures: list[str] = []

    def expect(label: str, ok: bool, detail: str = "") -> None:
        print(f"  {'ok' if ok else 'FAILED'}: {label}")
        if not ok:
            failures.append(label)
            if detail:
                print(f"    {detail}")

    def write_cg(
        path: str,
        events: str,
        totals: tuple[int, ...] | None,
        jcnds: tuple[tuple[int, int], ...] = (),
        jumps: tuple[int, ...] = (),
    ) -> None:
        parts = ["# callgrind format", f"events: {events}"]
        for taken, executed in jcnds:
            parts.append(f"jcnd={taken}/{executed} 0x401000")
        for count in jumps:
            parts.append(f"jump={count} 0x401020")
        if totals is not None:
            parts.append("totals: " + " ".join(str(x) for x in totals))
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("\n".join(parts) + "\n")

    root = tempfile.mkdtemp(prefix="ab-icount-selftest-")
    try:
        ev = "Ir Bc Bcm Bi Bim"
        row = "insert/paths"
        base_n = 20
        results: dict[str, dict[str, dict[str, float]]] = {"base": {}, "head": {}}
        for side, delta_per_iter in (
            ("base", (1000, 200, 20, 10, 0, 80, 30)),
            ("head", (950, 190, 18, 10, 0, 75, 28)),
        ):
            totals_by_n: dict[int, dict[str, int]] = {}
            for mult in (1, 2, 3):
                n = mult * base_n
                p = os.path.join(root, f"ok_{side}_{n}.out")
                vals = (
                    5000 + n * delta_per_iter[0],
                    500 + n * delta_per_iter[1],
                    50 + n * delta_per_iter[2],
                    10 + n * delta_per_iter[3],
                    2 + n * delta_per_iter[4],
                )
                bct_total = 100 + n * delta_per_iter[5]
                jmp_total = 20 + n * delta_per_iter[6]
                jcnds = ((bct_total // 2, n * 200), (bct_total - bct_total // 2, n * 50))
                jumps = (jmp_total // 2, jmp_total - jmp_total // 2)
                write_cg(p, ev, vals, jcnds=jcnds, jumps=jumps)
                totals_by_n[n] = parse_callgrind_totals(p)
            results[side][row] = compute_per_iter(side, row, base_n, totals_by_n)

        table, payload = format_report(
            [row], results, base_n, DEFAULT_LINEARITY_TOLERANCE, "aaaaaaa", "bbbbbbb"
        )
        expect(
            "valid synthetic totals produce Ir/Bc/Bcm table and collapsible jump table",
            "| `insert/paths` | 1,000.0 | 950.0 | -50.0 | -5.00% | 200.0 | 190.0 | -10.0 | 20.0 | 18.0 | -2.0 |" in table
            and "| `insert/paths` | 10.0 | 10.0 | +0.0 | 0.0 | 0.0 | +0.0 | 80.0 | 75.0 | -5.0 | 30.0 | 28.0 | -2.0 |" in table
            and abs(payload["summary"]["geomean_ir_ratio"] - 0.95) < 1e-9,
            table,
        )

        # Zero unconditional jumps per iteration (d1 == 0, d2 == 0) is valid.
        zero_jmp = {
            20: {"Ir": 10000, "Bc": 1000, "Bcm": 10, "Bi": 0, "Bim": 0, "Bct": 500, "Jmp": 12},
            40: {"Ir": 20000, "Bc": 2000, "Bcm": 20, "Bi": 0, "Bim": 0, "Bct": 1000, "Jmp": 12},
            60: {"Ir": 30000, "Bc": 3000, "Bcm": 30, "Bi": 0, "Bim": 0, "Bct": 1500, "Jmp": 12},
        }
        got_zero = compute_per_iter("head", "get_miss/random", 20, zero_jmp)
        expect("constant zero Jmp delta is accepted", got_zero["Jmp"] == 0.0)

        # Missing `totals:` line must fail.
        missing_totals = os.path.join(root, "missing_totals.out")
        write_cg(missing_totals, ev, None, jcnds=((1, 2),))
        try:
            parse_callgrind_totals(missing_totals)
            expect("missing totals: line fails", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("missing totals: line fails", "totals:" in str(err), str(err))

        # Missing branch event must fail.
        missing_branch = os.path.join(root, "missing_branch.out")
        write_cg(missing_branch, "Ir Bc Bcm Bi", (1000, 100, 10, 5), jcnds=((1, 2),))
        try:
            parse_callgrind_totals(missing_branch)
            expect("missing branch event (Bim) fails", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("missing branch event (Bim) fails", "Bim" in str(err), str(err))

        # Missing `jcnd=` lines when jumps were requested must fail.
        missing_jcnd = os.path.join(root, "missing_jcnd.out")
        write_cg(missing_jcnd, ev, (1000, 100, 10, 5, 0), jumps=(10,))
        try:
            parse_callgrind_totals(missing_jcnd, require_jumps=True)
            expect("missing jcnd= lines fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("missing jcnd= lines fail", "jcnd=" in str(err), str(err))

        # Non-linear Ir totals (> 0.5%) must fail.
        nonlin_ir = {
            20: {"Ir": 10000, "Bc": 100, "Bcm": 10, "Bi": 0, "Bim": 0, "Bct": 100, "Jmp": 50},
            40: {"Ir": 20000, "Bc": 200, "Bcm": 20, "Bi": 0, "Bim": 0, "Bct": 200, "Jmp": 100},
            60: {"Ir": 30200, "Bc": 300, "Bcm": 30, "Bi": 0, "Bim": 0, "Bct": 300, "Jmp": 150},
        }
        try:
            compute_per_iter("head", row, 20, nonlin_ir)
            expect("non-linear Ir totals fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("non-linear Ir totals fail", "non-linear Ir" in str(err), str(err))

        # Non-linear Bct totals (> 0.5%) must fail.
        nonlin_bct = {
            20: {"Ir": 10000, "Bc": 100, "Bcm": 10, "Bi": 0, "Bim": 0, "Bct": 1000, "Jmp": 50},
            40: {"Ir": 20000, "Bc": 200, "Bcm": 20, "Bi": 0, "Bim": 0, "Bct": 2000, "Jmp": 100},
            60: {"Ir": 30000, "Bc": 300, "Bcm": 30, "Bi": 0, "Bim": 0, "Bct": 3100, "Jmp": 150},
        }
        try:
            compute_per_iter("head", row, 20, nonlin_bct)
            expect("non-linear Bct totals fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("non-linear Bct totals fail", "non-linear Bct" in str(err), str(err))

        # Non-linear Jmp totals (> 0.5%) must fail.
        nonlin_jmp = {
            20: {"Ir": 10000, "Bc": 100, "Bcm": 10, "Bi": 0, "Bim": 0, "Bct": 100, "Jmp": 1000},
            40: {"Ir": 20000, "Bc": 200, "Bcm": 20, "Bi": 0, "Bim": 0, "Bct": 200, "Jmp": 2000},
            60: {"Ir": 30000, "Bc": 300, "Bcm": 30, "Bi": 0, "Bim": 0, "Bct": 300, "Jmp": 3100},
        }
        try:
            compute_per_iter("head", row, 20, nonlin_jmp)
            expect("non-linear Jmp totals fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("non-linear Jmp totals fail", "non-linear Jmp" in str(err), str(err))

        # Negative event totals must fail.
        neg_totals = os.path.join(root, "neg_totals.out")
        write_cg(neg_totals, ev, (1000, -5, 0, 0, 0), jcnds=((1, 2),))
        try:
            parse_callgrind_totals(neg_totals)
            expect("negative totals fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("negative totals fail", "negative" in str(err), str(err))

        # Duplicate event names must fail.
        dup_events = os.path.join(root, "dup_events.out")
        write_cg(dup_events, "Ir Bc Bcm Bi Bim Ir", (1000, 100, 10, 5, 0, 1000), jcnds=((1, 2),))
        try:
            parse_callgrind_totals(dup_events)
            expect("duplicate event names fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("duplicate event names fail", "duplicate" in str(err), str(err))

        # Conditional jump with taken > executed must fail.
        bad_jcnd = os.path.join(root, "bad_jcnd.out")
        write_cg(bad_jcnd, ev, (1000, 100, 10, 5, 0), jcnds=((5, 2),))
        try:
            parse_callgrind_totals(bad_jcnd)
            expect("jcnd taken > executed fails", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("jcnd taken > executed fails", "taken > executed" in str(err), str(err))

        # Truncated 3n totals omitting Bc/Bcm must fail instead of producing negative deltas.
        trunc_totals: dict[int, dict[str, int]] = {}
        for mult, vals in (
            (1, (10000, 2000, 100, 0, 0)),
            (2, (20000, 4000, 200, 0, 0)),
            (3, (30000,)),
        ):
            n = mult * 20
            p = os.path.join(root, f"trunc_{n}.out")
            write_cg(p, ev, vals, jcnds=((n * 10, n * 20),), jumps=(n * 5,))
            trunc_totals[n] = parse_callgrind_totals(p)
        try:
            compute_per_iter("head", row, 20, trunc_totals)
            expect("truncated 3n totals fail", False, "unexpectedly succeeded")
        except ValueError as err:
            expect("truncated 3n totals fail", "non-monotonic" in str(err), str(err))

        # Legitimate omitted trailing zeros (Bi=0, Bim=0) across n/2n/3n succeed.
        short_zero_totals: dict[int, dict[str, int]] = {}
        for mult in (1, 2, 3):
            n = mult * 20
            p = os.path.join(root, f"short_zero_{n}.out")
            write_cg(p, ev, (n * 500, n * 100, n * 5), jcnds=((n * 10, n * 20),), jumps=(n * 5,))
            short_zero_totals[n] = parse_callgrind_totals(p)
        got_short = compute_per_iter("head", row, 20, short_zero_totals)
        expect(
            "omitted trailing zero counters succeed",
            got_short["Ir"] == 500.0 and got_short["Bi"] == 0.0 and got_short["Bim"] == 0.0,
        )

        # Staging harness into a disposable dir never mutates caller's base_tree.
        fake_head = os.path.join(root, "fake_head")
        fake_base = os.path.join(root, "fake_base")
        os.makedirs(os.path.join(fake_head, "ci", "icount", "src"))
        os.makedirs(os.path.join(fake_base, "ci", "icount"))
        with open(os.path.join(fake_head, "ci", "icount", "Cargo.toml"), "w", encoding="utf-8") as h:
            h.write('[package]\nname = "iradix-icount"\n[dependencies]\niradix = { path = "../.." }\n')
        with open(os.path.join(fake_head, "ci", "icount", "src", "main.rs"), "w", encoding="utf-8") as h:
            h.write("fn main() {}\n")
        marker = os.path.join(fake_base, "ci", "icount", "caller-marker.txt")
        with open(marker, "w", encoding="utf-8") as h:
            h.write("do-not-delete")
        staged_dir = os.path.join(root, "staged-base")
        staged_manifest = stage_icount(fake_head, fake_base, staged_dir)
        staged_text = open(staged_manifest, encoding="utf-8").read()
        expect(
            "stage_icount leaves base_tree untouched and rewrites path",
            os.path.isfile(marker)
            and open(marker, encoding="utf-8").read() == "do-not-delete"
            and json.dumps(os.path.abspath(fake_base)) in staged_text,
            staged_text,
        )
    finally:
        shutil.rmtree(root, ignore_errors=True)

    print("selftest:", "FAILED" if failures else "ok")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--base-tree")
    parser.add_argument("--base-rev")
    parser.add_argument("--head-tree", default=".")
    parser.add_argument("--work-dir")
    parser.add_argument("--rustflags")
    parser.add_argument("--base-n", type=int, default=40)
    parser.add_argument(
        "--linearity-tolerance",
        type=float,
        default=DEFAULT_LINEARITY_TOLERANCE,
    )
    parser.add_argument("--json-out")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if bool(args.base_tree) == bool(args.base_rev):
        parser.error("specify exactly one of --base-tree or --base-rev")
    if args.base_n <= 0:
        parser.error("--base-n must be positive")
    if not (0.0 < args.linearity_tolerance < 1.0):
        parser.error("--linearity-tolerance must be in (0, 1)")

    if args.work_dir:
        markdown, payload = run_ab_icount(
            args.base_tree,
            args.base_rev,
            args.head_tree,
            args.work_dir,
            args.rustflags,
            args.base_n,
            args.linearity_tolerance,
        )
    else:
        tmp = tempfile.mkdtemp(prefix="ab-icount-")
        try:
            markdown, payload = run_ab_icount(
                args.base_tree,
                args.base_rev,
                args.head_tree,
                tmp,
                args.rustflags,
                args.base_n,
                args.linearity_tolerance,
            )
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    if args.json_out:
        out_dir = os.path.dirname(os.path.abspath(args.json_out))
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, indent=2)
            handle.write("\n")

    sys.stdout.write(markdown)
    return 0


if __name__ == "__main__":
    sys.exit(main())
