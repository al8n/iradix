#!/usr/bin/env python3
"""Compare alternating ABBA Criterion benchmarks between base and head.

Run by `.github/workflows/benchmark.yml` after `ci/ab_bench.sh`; `--selftest`
checks multi-round ABBA pairing, legacy single-round pairing, head-only
baseline fallback, JSON emission, and fail-closed error handling on synthetic
Criterion trees.

# What it reads

`ci/ab_bench.sh` runs each common bench target for `R` alternating rounds
(default `R = 2`, order ABBA) into one shared Criterion home, saving baselines
`base-r0..base-r{R-1}` and `head-r0..head-r{R-1}` (single-round `base`/`head`
baselines are also accepted). For each benchmark present on both sides, this
script checks that every round completed on both sides, takes each side's
median across rounds (for `R = 2`, the arithmetic mean of AB and BA, which
cancels linear runner drift), and reports `head / base`.

# Graceful head-only fallback

When `ab-meta.json` records `"mode": "head-only"` (because the base revision
lacks any bench target declared by head), or when `--allow-head-only` is passed
and the base produced zero estimates while head produced valid estimates (for
example, filtering to a newly added benchmark group), this script renders a
head-only baseline table instead of failing. Missing or corrupt head estimates
always fail.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import statistics
import sys
from typing import Any

BASE = "base"
HEAD = "head"
NOTABLE = 0.05

BASELINE_RE = re.compile(r"^(base|head)(?:-r([0-9]+))?$")


def die(message: str) -> None:
    print(f"\n**A/B comparison failed:** {message}\n", file=sys.stderr)
    sys.exit(1)


def load_rounds(
    criterion_home: str,
) -> tuple[dict[str, dict[int, tuple[str, float]]], dict[str, dict[int, tuple[str, float]]]]:
    """Load `{bench_key: {round_idx: (full_id, median_ns)}}` for base and head."""
    sides: dict[str, dict[str, dict[int, tuple[str, float]]]] = {BASE: {}, HEAD: {}}
    seen_style: dict[tuple[str, str], str] = {}

    for dirpath, _dirnames, filenames in os.walk(criterion_home):
        if "estimates.json" not in filenames:
            continue
        leaf = os.path.basename(dirpath)
        match = BASELINE_RE.match(leaf)
        if not match:
            continue
        side = match.group(1)
        round_str = match.group(2)
        style = "indexed" if round_str is not None else "legacy"
        round_idx = int(round_str) if round_str is not None else 0

        key = os.path.relpath(os.path.dirname(dirpath), criterion_home)
        prev_style = seen_style.get((side, key))
        if prev_style is not None and prev_style != style:
            die(
                f"mixed legacy `{side}` and indexed `{side}-rN` baselines for `{key}` "
                f"under `{criterion_home}`"
            )
        seen_style[(side, key)] = style

        estimates = os.path.join(dirpath, "estimates.json")
        try:
            with open(estimates, encoding="utf-8") as handle:
                median = float(json.load(handle)["median"]["point_estimate"])
        except (OSError, ValueError, KeyError, TypeError) as err:
            die(f"cannot read the median in `{estimates}`: {err}")
        if not math.isfinite(median) or median <= 0:
            die(f"non-positive or non-finite median ({median}) in `{estimates}`")

        name = key.replace(os.sep, "/")
        bench_json = os.path.join(dirpath, "benchmark.json")
        try:
            with open(bench_json, encoding="utf-8") as handle:
                data = json.load(handle)
                if isinstance(data, dict) and data.get("full_id"):
                    name = str(data["full_id"])
        except (OSError, ValueError):
            pass

        sides[side].setdefault(key, {})[round_idx] = (name, median)

    return sides[BASE], sides[HEAD]


def duration(ns: float) -> str:
    for unit, scale in (("s", 1e9), ("ms", 1e6), ("µs", 1e3)):
        if ns >= scale:
            return f"{ns / scale:.3g} {unit}"
    return f"{ns:.3g} ns"


def abba_pattern(rounds: int) -> str:
    tokens = []
    for r in range(rounds):
        tokens.append("AB" if r % 2 == 0 else "BA")
    return "".join(tokens)


def parse_expected_rounds(meta: dict[str, Any] | None) -> int | None:
    if not meta or "rounds" not in meta or meta["rounds"] is None:
        return None
    val = meta["rounds"]
    if isinstance(val, bool) or not isinstance(val, int) or val <= 0:
        die(f"invalid `rounds` in metadata: {val!r}")
    return val


def validate_side_rounds(
    side_name: str,
    side_data: dict[str, dict[int, tuple[str, float]]],
    expected_rounds: int | None,
) -> int:
    """Require every benchmark on `side_name` to hold exact contiguous rounds `0..R-1`."""
    if not side_data:
        return 0
    inferred = expected_rounds
    for key in sorted(side_data):
        rdict = side_data[key]
        indices = sorted(rdict)
        name = rdict[indices[0]][0]
        if inferred is None:
            inferred = len(indices)
        want = list(range(inferred))
        if indices != want:
            die(
                f"incomplete or unexpected rounds on `{side_name}` for `{name}`: "
                f"got {indices}, expected {want}"
            )
    assert inferred is not None
    return inferred


def render_head_only(
    head: dict[str, dict[int, tuple[str, float]]],
    base_rev: str,
    head_rev: str,
    host: str,
    meta: dict[str, Any] | None,
    reason: str,
    expected_rounds: int | None = None,
) -> tuple[str, dict[str, Any]]:
    if not head:
        die("head-only fallback selected, but no head benchmark results were found")
    rounds = validate_side_rounds(HEAD, head, expected_rounds)

    rows: list[dict[str, Any]] = []
    for key in sorted(head):
        rdict = head[key]
        r_indices = sorted(rdict)
        name = rdict[r_indices[0]][0]
        vals = [rdict[r][1] for r in r_indices]
        med = statistics.median(vals)
        rows.append(
            {
                "key": key,
                "id": name,
                "head_ns": med,
                "head_rounds_ns": vals,
                "rounds": rounds,
            }
        )
    rows.sort(key=lambda r: r["id"])

    lines = ["## Benchmarks: head-only baseline (graceful fallback)", ""]
    lines.append(f"- base `{base_rev}`, head `{head_rev}`")
    lines.append(f"- host: {host}")
    lines.append(f"- fallback reason: {reason}")
    if meta:
        if meta.get("rustflags_var") and meta.get("rustflags"):
            lines.append(
                f"- rustflags: `{meta['rustflags_var']}={meta['rustflags']}`"
            )
        if meta.get("filter"):
            lines.append(f"- filter: `{meta['filter']}`")
        elif "comparison" in (meta.get("only_head") or []) and meta.get(
            "default_comparison_filter"
        ):
            lines.append(
                f"- filter: `{meta['default_comparison_filter']}` (default for `comparison`)"
            )
    lines.append(
        f"- {len(rows)} benchmarks measured on head across {rounds} round(s) "
        "(informational, no base pair)"
    )
    lines += ["", "| benchmark | head |", "|---|---:|"]
    for row in rows:
        lines.append(f"| `{row['id']}` | {duration(row['head_ns'])} |")

    payload: dict[str, Any] = {
        "mode": "head-only",
        "base_rev": base_rev,
        "head_rev": head_rev,
        "host": host,
        "rounds": rounds,
        "fallback_reason": reason,
        "meta": meta or {},
        "summary": {"count": len(rows)},
        "rows": rows,
    }
    return "\n".join(lines) + "\n", payload


def build_report(
    criterion_home: str,
    base_rev: str,
    head_rev: str,
    host: str,
    meta: dict[str, Any] | None = None,
    allow_head_only: bool = False,
) -> tuple[str, dict[str, Any]]:
    base, head = load_rounds(criterion_home)
    expected_rounds = parse_expected_rounds(meta)

    if head:
        head_rounds = validate_side_rounds(HEAD, head, expected_rounds)
    else:
        head_rounds = 0
    if base:
        base_rounds = validate_side_rounds(BASE, base, expected_rounds)
    else:
        base_rounds = 0

    meta_head_only = bool(meta and meta.get("mode") == "head-only")
    if meta_head_only:
        reason = (meta or {}).get("fallback_reason") or "base lacks common bench targets"
        return render_head_only(
            head, base_rev, head_rev, host, meta, reason, expected_rounds=expected_rounds
        )

    if not head:
        die(f"no `{HEAD}` results under `{criterion_home}`: the head side did not run")

    if not base:
        if allow_head_only:
            reason = (
                f"base `{base_rev}` produced no estimates for the selected filter/targets; "
                "reporting head-only baseline"
            )
            return render_head_only(
                head, base_rev, head_rev, host, meta, reason, expected_rounds=expected_rounds
            )
        die(f"no `{BASE}` results under `{criterion_home}`: the base side did not run")

    if base_rounds != head_rounds:
        die(
            f"mismatched rounds between base and head: "
            f"base has {base_rounds} round(s), head has {head_rounds} round(s)"
        )

    common = sorted(set(base) & set(head))
    if not common:
        if allow_head_only:
            reason = (
                f"base `{base_rev}` and head `{head_rev}` share no matching benchmark IDs; "
                "reporting head-only baseline"
            )
            return render_head_only(
                head, base_rev, head_rev, host, meta, reason, expected_rounds=expected_rounds
            )
        die("the two sides measured no benchmark in common, so there is nothing to compare")

    rows: list[dict[str, Any]] = []
    max_rounds = head_rounds
    for key in common:
        b_rounds = base[key]
        h_rounds = head[key]
        b_indices = sorted(b_rounds)
        h_indices = sorted(h_rounds)
        if b_indices != h_indices:
            name = b_rounds[b_indices[0]][0]
            die(
                f"mismatched rounds for `{name}`: base has {b_indices}, "
                f"head has {h_indices}"
            )
        name = h_rounds[h_indices[0]][0]
        b_vals = [b_rounds[r][1] for r in b_indices]
        h_vals = [h_rounds[r][1] for r in h_indices]
        base_ns = statistics.median(b_vals)
        head_ns = statistics.median(h_vals)
        ratio = head_ns / base_ns
        round_ratios = [h / b for b, h in zip(b_vals, h_vals)]
        half_spread = 0.5 * (max(round_ratios) - min(round_ratios)) if len(round_ratios) > 1 else 0.0
        rows.append(
            {
                "key": key,
                "id": name,
                "base_ns": base_ns,
                "head_ns": head_ns,
                "ratio": ratio,
                "change_pct": (ratio - 1.0) * 100.0,
                "rounds": len(b_indices),
                "base_rounds_ns": b_vals,
                "head_rounds_ns": h_vals,
                "round_ratios": round_ratios,
                "half_spread": half_spread,
            }
        )

    rows.sort(key=lambda r: (-r["ratio"], r["id"]))

    ratios = [r["ratio"] for r in rows]
    geomean = math.exp(sum(math.log(r) for r in ratios) / len(ratios))
    slower = sum(1 for r in ratios if r > 1.0 + NOTABLE)
    faster = sum(1 for r in ratios if r < 1.0 - NOTABLE)

    only_base_ids = [
        base[k][min(base[k])][0] for k in sorted(set(base) - set(head))
    ]
    only_head_ids = [
        head[k][min(head[k])][0] for k in sorted(set(head) - set(base))
    ]

    lines = ["## Benchmarks: head against base (same-runner ABBA)", ""]
    lines.append(f"- base `{base_rev}`, head `{head_rev}`")
    if base_rev == head_rev:
        lines.append(
            "- base and head are the same commit, so every change below is this "
            "runner's noise floor"
        )
    lines.append(f"- host: {host}")
    lines.append(
        f"- schedule: {max_rounds} round(s) per target (`{abba_pattern(max_rounds)}`)"
    )
    if meta:
        if meta.get("rustflags_var") and meta.get("rustflags"):
            lines.append(
                f"- rustflags: `{meta['rustflags_var']}={meta['rustflags']}`"
            )
        if meta.get("filter"):
            lines.append(f"- filter: `{meta['filter']}`")
        elif "comparison" in (meta.get("common") or []) and meta.get(
            "default_comparison_filter"
        ):
            lines.append(
                f"- filter: `{meta['default_comparison_filter']}` (default for `comparison`)"
            )
        if meta.get("only_base"):
            targets = ", ".join(f"`{t}`" for t in meta["only_base"])
            lines.append(f"- bench targets only on base: {targets}")
        if meta.get("only_head"):
            targets = ", ".join(f"`{t}`" for t in meta["only_head"])
            lines.append(f"- bench targets only on head: {targets}")
    lines.append(
        f"- {len(rows)} benchmarks; geometric mean head/base {geomean:.3f}; "
        f"{slower} slower and {faster} faster by more than {NOTABLE:.0%}"
    )
    lines.append(
        "- informational: criterion `--quick` medians across alternating rounds on a "
        "shared runner, with no failure threshold"
    )
    if only_base_ids:
        names = ", ".join(f"`{n}`" for n in only_base_ids)
        lines.append(f"- only the base measured: {names}")
    if only_head_ids:
        names = ", ".join(f"`{n}`" for n in only_head_ids)
        lines.append(f"- only the head measured: {names}")

    if max_rounds > 1:
        lines += [
            "",
            "| benchmark | base | head | head/base | change | round spread |",
            "|---|---:|---:|---:|---:|---:|",
        ]
        for row in rows:
            lines.append(
                f"| `{row['id']}` | {duration(row['base_ns'])} | "
                f"{duration(row['head_ns'])} | {row['ratio']:.3f} | "
                f"{row['ratio'] - 1:+.1%} | ±{row['half_spread']:.1%} |"
            )
    else:
        lines += [
            "",
            "| benchmark | base | head | head/base | change |",
            "|---|---:|---:|---:|---:|",
        ]
        for row in rows:
            lines.append(
                f"| `{row['id']}` | {duration(row['base_ns'])} | "
                f"{duration(row['head_ns'])} | {row['ratio']:.3f} | "
                f"{row['ratio'] - 1:+.1%} |"
            )

    payload = {
        "mode": "ab",
        "base_rev": base_rev,
        "head_rev": head_rev,
        "host": host,
        "rounds": max_rounds,
        "meta": meta or {},
        "summary": {
            "count": len(rows),
            "geomean": geomean,
            "slower_gt_5pct": slower,
            "faster_gt_5pct": faster,
        },
        "only_base": only_base_ids,
        "only_head": only_head_ids,
        "rows": rows,
    }
    return "\n".join(lines) + "\n", payload


def selftest() -> int:
    """Run synthetic tests for ABBA pairing, fallback, JSON output, and refusals."""
    import shutil
    import subprocess
    import tempfile

    def tree(
        baselines: dict[str, dict[str, float]],
        broken: str | None = None,
    ) -> str:
        root = tempfile.mkdtemp(prefix="ab-compare-selftest-")
        for baseline, benches in baselines.items():
            for bench, ns in benches.items():
                path = os.path.join(root, *bench.split("/"), baseline)
                os.makedirs(path, exist_ok=True)
                with open(os.path.join(path, "estimates.json"), "w", encoding="utf-8") as handle:
                    if bench == broken:
                        handle.write("{")
                    else:
                        json.dump({"median": {"point_estimate": ns}}, handle)
                with open(os.path.join(path, "benchmark.json"), "w", encoding="utf-8") as handle:
                    json.dump({"full_id": bench}, handle)
        return root

    def run(
        root: str,
        base_rev: str = "b" * 7,
        head_rev: str = "h" * 7,
        extra: list[str] | None = None,
    ) -> tuple[int, str]:
        cmd = [
            sys.executable,
            os.path.abspath(__file__),
            "--criterion-home",
            root,
            "--base-rev",
            base_rev,
            "--head-rev",
            head_rev,
            "--host",
            "selftest",
        ]
        if extra:
            cmd.extend(extra)
        proc = subprocess.run(cmd, capture_output=True, text=True)
        return proc.returncode, proc.stdout + proc.stderr

    failures: list[str] = []

    def expect(label: str, ok: bool, output: str = "") -> None:
        print(f"  {'ok' if ok else 'FAILED'}: {label}")
        if not ok:
            failures.append(label)
            if output:
                print("    " + output.replace("\n", "\n    "))

    roots: list[str] = []
    try:
        # 1. Multi-round ABBA with linear drift cancellation + JSON output.
        root = tree(
            {
                "base-r0": {"insert/iradix/random/1000": 100.0, "get_hit/iradix/paths/1000": 100.0},
                "head-r0": {"insert/iradix/random/1000": 111.0, "get_hit/iradix/paths/1000": 81.0},
                "head-r1": {"insert/iradix/random/1000": 112.0, "get_hit/iradix/paths/1000": 82.0},
                "base-r1": {"insert/iradix/random/1000": 103.0, "get_hit/iradix/paths/1000": 103.0},
            }
        )
        roots.append(root)
        json_out = os.path.join(root, "out.json")
        code, out = run(root, extra=["--json-out", json_out])
        expect("ABBA 2-round run exits 0", code == 0, out)
        expect("ABBA schedule noted", "`ABBA`" in out and "round spread" in out, out)
        expect(
            "slowdown sorts before speedup",
            out.find("`insert/iradix/random/1000`") < out.find("`get_hit/iradix/paths/1000`"),
            out,
        )
        expect("JSON artifact written with 2 rows", os.path.isfile(json_out), out)
        if os.path.isfile(json_out):
            data = json.load(open(json_out, encoding="utf-8"))
            expect(
                "JSON summary has geomean and counts",
                data["mode"] == "ab"
                and data["rounds"] == 2
                and data["summary"]["count"] == 2
                and data["summary"]["slower_gt_5pct"] == 1
                and data["summary"]["faster_gt_5pct"] == 1,
                json.dumps(data),
            )

        # 2. Legacy single-round baselines still work.
        root = tree(
            {
                BASE: {"g/a": 100.0, "g/b": 100.0, "g/gone": 50.0},
                HEAD: {"g/a": 110.0, "g/b": 80.0, "g/new": 70.0},
            }
        )
        roots.append(root)
        code, out = run(root)
        expect("legacy single-round exits 0", code == 0, out)
        expect("unpaired rows named", "`g/gone`" in out and "`g/new`" in out, out)
        expect("not called noise when commits differ", "noise" not in out, out)

        code, out = run(root, base_rev="h" * 7, head_rev="h" * 7)
        expect("same commit called noise floor", "noise floor" in out, out)

        # 3. Fail-closed checks in strict mode.
        root = tree({"base-r0": {"g/a": 100.0}})
        roots.append(root)
        code, out = run(root)
        expect("missing head fails", code == 1 and "head side did not run" in out, out)

        root = tree({"head-r0": {"g/a": 100.0}})
        roots.append(root)
        code, out = run(root)
        expect("missing base fails in strict mode", code == 1 and "base side did not run" in out, out)

        # 4. Graceful head-only fallback when allowed or recorded in meta.
        code, out = run(root, extra=["--allow-head-only"])
        expect(
            "missing base succeeds with --allow-head-only",
            code == 0 and "head-only baseline" in out and "`g/a`" in out,
            out,
        )

        meta_path = os.path.join(root, "ab-meta.json")
        with open(meta_path, "w", encoding="utf-8") as handle:
            json.dump(
                {"mode": "head-only", "fallback_reason": "base lacks comparison"},
                handle,
            )
        code, out = run(root, extra=["--meta", meta_path])
        expect(
            "meta mode=head-only succeeds",
            code == 0 and "base lacks comparison" in out and "`g/a`" in out,
            out,
        )

        # 5. Mismatched round indices must fail.
        root = tree(
            {
                "base-r0": {"g/a": 100.0},
                "base-r1": {"g/a": 101.0},
                "head-r0": {"g/a": 100.0},
            }
        )
        roots.append(root)
        code, out = run(root)
        expect("mismatched rounds fail", code == 1 and "mismatched rounds" in out, out)

        # 6. Nothing in common fails in strict mode.
        root = tree({"base-r0": {"g/a": 100.0}, "head-r0": {"g/b": 100.0}})
        roots.append(root)
        code, out = run(root)
        expect("nothing in common fails", code == 1 and "nothing to compare" in out, out)

        # 7. Corrupt estimate fails even with --allow-head-only.
        root = tree({"head-r0": {"g/a": 100.0}}, broken="g/a")
        roots.append(root)
        code, out = run(root, extra=["--allow-head-only"])
        expect("corrupt estimate fails", code == 1 and "cannot read" in out, out)

        # 8. Non-positive estimate fails.
        root = tree({"base-r0": {"g/a": 0.0}, "head-r0": {"g/a": 100.0}})
        roots.append(root)
        code, out = run(root)
        expect("non-positive estimate fails", code == 1 and "non-positive" in out, out)

        # 9. Missing round against meta.rounds=2 fails even when both sides omit r1.
        root = tree({"base-r0": {"g/a": 100.0}, "head-r0": {"g/a": 100.0}})
        roots.append(root)
        meta2 = os.path.join(root, "meta-2r.json")
        with open(meta2, "w", encoding="utf-8") as handle:
            json.dump({"mode": "ab", "rounds": 2}, handle)
        code, out = run(root, extra=["--meta", meta2])
        expect(
            "2-round meta with only r0 fails",
            code == 1 and "incomplete or unexpected rounds" in out,
            out,
        )

        # 10. Head-only report with non-zero starting round (head-r1 only) fails.
        root = tree({"head-r1": {"g/a": 100.0}})
        roots.append(root)
        meta_ho = os.path.join(root, "meta-ho.json")
        with open(meta_ho, "w", encoding="utf-8") as handle:
            json.dump({"mode": "head-only", "rounds": 1}, handle)
        code, out = run(root, extra=["--meta", meta_ho])
        expect(
            "head-only with only head-r1 fails",
            code == 1 and "incomplete or unexpected rounds" in out,
            out,
        )

        # 11. Gap in round indices ([0, 2]) fails without meta.
        root = tree(
            {
                "base-r0": {"g/a": 100.0},
                "base-r2": {"g/a": 102.0},
                "head-r0": {"g/a": 100.0},
                "head-r2": {"g/a": 102.0},
            }
        )
        roots.append(root)
        code, out = run(root)
        expect(
            "round index gap [0, 2] fails",
            code == 1 and "incomplete or unexpected rounds" in out,
            out,
        )

        # 12. Inconsistent round counts across benchmarks fail.
        root = tree(
            {
                "base-r0": {"g/a": 100.0, "g/b": 100.0},
                "base-r1": {"g/a": 101.0},
                "head-r0": {"g/a": 100.0, "g/b": 100.0},
                "head-r1": {"g/a": 101.0},
            }
        )
        roots.append(root)
        code, out = run(root)
        expect(
            "inconsistent round counts across benchmarks fail",
            code == 1 and "incomplete or unexpected rounds" in out,
            out,
        )
    finally:
        for root in roots:
            shutil.rmtree(root, ignore_errors=True)

    print("selftest:", "FAILED" if failures else "ok")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--criterion-home")
    parser.add_argument("--base-rev")
    parser.add_argument("--head-rev")
    parser.add_argument("--host", default="unknown")
    parser.add_argument("--meta")
    parser.add_argument("--allow-head-only", action="store_true")
    parser.add_argument("--json-out")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if not (args.criterion_home and args.base_rev and args.head_rev):
        parser.error("--criterion-home, --base-rev and --head-rev are required")

    meta: dict[str, Any] | None = None
    if args.meta:
        try:
            with open(args.meta, encoding="utf-8") as handle:
                meta = json.load(handle)
        except (OSError, ValueError) as err:
            die(f"cannot read metadata `{args.meta}`: {err}")

    markdown, payload = build_report(
        args.criterion_home,
        args.base_rev,
        args.head_rev,
        args.host,
        meta=meta,
        allow_head_only=args.allow_head_only,
    )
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
