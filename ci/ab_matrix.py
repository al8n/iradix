#!/usr/bin/env python3
"""Aggregate multi-OS/arch Criterion contender sweep artifacts into a summary.

Run by `.github/workflows/benchmark.yml`'s `summary` job after
`matrix-dispatch`. Reads each platform's downloaded artifact directory
(`meta.txt` + Criterion `<baseline>/estimates.json` and `benchmark.json`),
renders a cross-OS `iradix` overview table plus per-platform contender tables
for `$GITHUB_STEP_SUMMARY`, and optionally writes a structured JSON artifact.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys
from typing import Any

PLATFORM_ORDER = (
    "ubuntu-x86_64",
    "ubuntu-aarch64",
    "macos-aarch64",
    "windows-x86_64",
)
GROUP_ORDER = (
    "insert",
    "get_hit",
    "get_miss",
    "iter",
    "remove",
    "snapshot_insert",
)
CONTENDER_ORDER = (
    "iradix",
    "radix_trie",
    "patricia_tree",
    "qp_trie",
    "im",
    "btreemap",
)
PARAM_ORDER = (
    "random/1000",
    "random/10000",
    "paths/1000",
    "paths/10000",
)


def die(message: str) -> None:
    print(f"ab_matrix error: {message}", file=sys.stderr)
    sys.exit(1)


def order_key(value: str, preferred: tuple[str, ...]) -> tuple[int, str]:
    try:
        return (preferred.index(value), value)
    except ValueError:
        return (len(preferred), value)


def duration(ns: float) -> str:
    for unit, scale in (("s", 1e9), ("ms", 1e6), ("µs", 1e3)):
        if ns >= scale:
            return f"{ns / scale:.3g} {unit}"
    return f"{ns:.3g} ns"


def read_meta(leg_dir: str, fallback_label: str) -> dict[str, str]:
    meta: dict[str, str] = {"label": fallback_label}
    meta_path = os.path.join(leg_dir, "meta.txt")
    if not os.path.isfile(meta_path):
        return meta
    with open(meta_path, encoding="utf-8", errors="replace") as handle:
        for raw in handle:
            line = raw.rstrip("\r\n")
            if "=" not in line:
                continue
            k, v = line.split("=", 1)
            k = k.strip()
            if k:
                meta[k] = v.strip()
    return meta


def parse_bench_identity(
    bench_json_path: str, rel_key: str
) -> tuple[str, str, str, str]:
    """Return `(group, contender, param, full_id)` from `benchmark.json` or path."""
    group = ""
    contender = ""
    param = ""
    full_id = rel_key.replace(os.sep, "/")

    if os.path.isfile(bench_json_path):
        try:
            with open(bench_json_path, encoding="utf-8") as handle:
                data = json.load(handle)
            if isinstance(data, dict):
                group = str(data.get("group_id") or "")
                contender = str(data.get("function_id") or "")
                param = str(data.get("value_str") or "")
                if data.get("full_id"):
                    full_id = str(data["full_id"])
        except (OSError, ValueError):
            pass

    if not group:
        parts = full_id.split("/")
        group = parts[0] if parts else full_id
        if not contender and len(parts) >= 2:
            contender = parts[1]
        if not param and len(parts) >= 3:
            param = "/".join(parts[2:])
    if not contender:
        contender = "default"
    if not param:
        param = "default"
    return group, contender, param, full_id


def load_platform(leg_dir: str, baseline: str) -> tuple[dict[str, str], list[dict[str, Any]]]:
    dirname = os.path.basename(os.path.normpath(leg_dir))
    fallback_label = dirname.removeprefix("matrix-results-")
    meta = read_meta(leg_dir, fallback_label)

    rows: list[dict[str, Any]] = []
    for dirpath, _dirnames, filenames in os.walk(leg_dir):
        if os.path.basename(dirpath) != baseline or "estimates.json" not in filenames:
            continue
        est_path = os.path.join(dirpath, "estimates.json")
        try:
            with open(est_path, encoding="utf-8") as handle:
                median_ns = float(json.load(handle)["median"]["point_estimate"])
        except (OSError, ValueError, KeyError, TypeError) as err:
            die(f"cannot read median in `{est_path}`: {err}")
        if not math.isfinite(median_ns) or median_ns <= 0:
            die(f"non-positive or non-finite median ({median_ns}) in `{est_path}`")

        rel_key = os.path.relpath(os.path.dirname(dirpath), leg_dir)
        group, contender, param, full_id = parse_bench_identity(
            os.path.join(dirpath, "benchmark.json"), rel_key
        )
        rows.append(
            {
                "group": group,
                "contender": contender,
                "param": param,
                "full_id": full_id,
                "median_ns": median_ns,
            }
        )

    if not rows:
        die(
            f"platform `{meta['label']}` under `{leg_dir}` produced no `{baseline}` "
            "Criterion estimates"
        )
    return meta, rows


def build_summary(input_dir: str, baseline: str) -> tuple[str, dict[str, Any]]:
    if not os.path.isdir(input_dir):
        die(f"input directory does not exist: `{input_dir}`")

    leg_dirs = sorted(
        os.path.join(input_dir, entry)
        for entry in os.listdir(input_dir)
        if os.path.isdir(os.path.join(input_dir, entry))
    )
    if not leg_dirs:
        die(f"no platform result directories found under `{input_dir}`")

    platforms: list[tuple[dict[str, str], list[dict[str, Any]]]] = []
    for leg_dir in leg_dirs:
        platforms.append(load_platform(leg_dir, baseline))

    platforms.sort(key=lambda item: order_key(item[0]["label"], PLATFORM_ORDER))

    labels = [meta["label"] for meta, _ in platforms]
    if len(set(labels)) != len(labels):
        die(f"duplicate platform labels discovered: {labels}")

    lines: list[str] = ["## Cross-OS / Cross-Arch Contender Benchmark Summary", ""]
    shas = sorted({m.get("sha", "") for m, _ in platforms if m.get("sha")})
    filters = sorted({m.get("filter", "") for m, _ in platforms if m.get("filter")})
    if shas:
        lines.append(f"- commit: `{', '.join(shas)}`")
    if filters:
        lines.append(f"- filter: `{', '.join(filters)}`")
    lines.append(
        "- mode: Criterion `--quick` medians (lower is better; fastest contender per column in **bold**)"
    )
    lines += [
        "",
        "### Runners",
        "",
        "| platform | os | arch | cpu | rustc | benchmarks |",
        "|---|---|---|---|---|---:|",
    ]
    for meta, rows in platforms:
        lines.append(
            f"| `{meta['label']}` | `{meta.get('os', 'unknown')}` | "
            f"`{meta.get('arch', 'unknown')}` | {meta.get('cpu', 'unknown')} | "
            f"`{meta.get('rustc', 'unknown')}` | {len(rows)} |"
        )

    # Cross-OS `iradix` comparison table.
    iradix_keys: set[tuple[str, str]] = set()
    iradix_lookup: dict[str, dict[tuple[str, str], float]] = {}
    for meta, rows in platforms:
        label = meta["label"]
        per_plat: dict[tuple[str, str], float] = {}
        for r in rows:
            if r["contender"] == "iradix":
                key = (r["group"], r["param"])
                iradix_keys.add(key)
                per_plat[key] = r["median_ns"]
        iradix_lookup[label] = per_plat

    if iradix_keys:
        sorted_iradix_keys = sorted(
            iradix_keys,
            key=lambda gp: (
                order_key(gp[0], GROUP_ORDER),
                order_key(gp[1], PARAM_ORDER),
            ),
        )
        lines += ["", "### `iradix` Across Platforms", ""]
        header = "| group / dataset | " + " | ".join(f"`{lbl}`" for lbl in labels) + " |"
        sep = "|---|" + "|".join("---:" for _ in labels) + "|"
        lines += [header, sep]
        for grp, param in sorted_iradix_keys:
            cells = [f"`{grp}` / `{param}`"]
            for lbl in labels:
                val = iradix_lookup[lbl].get((grp, param))
                cells.append(duration(val) if val is not None else "—")
            lines.append("| " + " | ".join(cells) + " |")

    # Per-platform contender tables grouped by operation.
    json_platforms: dict[str, Any] = {}
    for meta, rows in platforms:
        label = meta["label"]
        lines += ["", f"### `{label}` ({meta.get('cpu', 'unknown')})", ""]

        by_group: dict[str, dict[str, dict[str, float]]] = {}
        for r in rows:
            by_group.setdefault(r["group"], {}).setdefault(r["contender"], {})[
                r["param"]
            ] = r["median_ns"]

        json_platforms[label] = {
            "meta": meta,
            "groups": by_group,
        }

        for grp in sorted(by_group, key=lambda g: order_key(g, GROUP_ORDER)):
            contender_map = by_group[grp]
            contenders = sorted(
                contender_map, key=lambda c: order_key(c, CONTENDER_ORDER)
            )
            params = sorted(
                {p for cmap in contender_map.values() for p in cmap},
                key=lambda p: order_key(p, PARAM_ORDER),
            )
            best_by_param = {
                p: min(cmap[p] for cmap in contender_map.values() if p in cmap)
                for p in params
            }

            lines += [f"#### `{grp}`", ""]
            lines.append("| crate | " + " | ".join(f"`{p}`" for p in params) + " |")
            lines.append("|---|" + "|".join("---:" for _ in params) + "|")
            for contender in contenders:
                label_cell = f"**{contender}**" if contender == "iradix" else contender
                cells = [label_cell]
                for p in params:
                    val = contender_map[contender].get(p)
                    if val is None:
                        cells.append("—")
                    else:
                        formatted = duration(val)
                        if val == best_by_param[p]:
                            formatted = f"**{formatted}**"
                        cells.append(formatted)
                lines.append("| " + " | ".join(cells) + " |")
            lines.append("")

    payload: dict[str, Any] = {
        "baseline": baseline,
        "platforms": json_platforms,
    }
    return "\n".join(lines).rstrip() + "\n", payload


def selftest() -> int:
    """Verify multi-platform aggregation, bolding, JSON output, and refusals."""
    import shutil
    import subprocess
    import tempfile

    failures: list[str] = []

    def expect(label: str, ok: bool, detail: str = "") -> None:
        print(f"  {'ok' if ok else 'FAILED'}: {label}")
        if not ok:
            failures.append(label)
            if detail:
                print("    " + detail.replace("\n", "\n    "))

    def write_bench(
        leg_dir: str,
        group: str,
        contender: str,
        param: str,
        ns: float,
        broken: bool = False,
    ) -> None:
        safe_param = param.replace("/", "_")
        bdir = os.path.join(leg_dir, "target", "criterion", group, contender, safe_param, "matrix")
        os.makedirs(bdir, exist_ok=True)
        with open(os.path.join(bdir, "estimates.json"), "w", encoding="utf-8") as handle:
            if broken:
                handle.write("{")
            else:
                json.dump({"median": {"point_estimate": ns}}, handle)
        with open(os.path.join(bdir, "benchmark.json"), "w", encoding="utf-8") as handle:
            json.dump(
                {
                    "group_id": group,
                    "function_id": contender,
                    "value_str": param,
                    "full_id": f"{group}/{contender}/{param}",
                },
                handle,
            )

    def run(input_dir: str, extra: list[str] | None = None) -> tuple[int, str]:
        cmd = [
            sys.executable,
            os.path.abspath(__file__),
            "--input-dir",
            input_dir,
        ]
        if extra:
            cmd.extend(extra)
        proc = subprocess.run(cmd, capture_output=True, text=True)
        return proc.returncode, proc.stdout + proc.stderr

    roots: list[str] = []
    try:
        # 1. Valid two-platform contender sweep.
        root = tempfile.mkdtemp(prefix="ab-matrix-selftest-")
        roots.append(root)
        for label, os_name, arch, cpu, scale in (
            ("ubuntu-x86_64", "ubuntu-latest", "x86_64", "AMD EPYC", 1.0),
            ("macos-aarch64", "macos-latest", "aarch64", "Apple M1", 0.8),
        ):
            leg = os.path.join(root, f"matrix-results-{label}")
            os.makedirs(leg, exist_ok=True)
            with open(os.path.join(leg, "meta.txt"), "w", encoding="utf-8") as handle:
                handle.write(
                    f"label={label}\nos={os_name}\narch={arch}\ncpu={cpu}\n"
                    "rustc=rustc 1.95.0\nsha=abcdef1\n"
                )
            write_bench(leg, "insert", "iradix", "paths/1000", 120_000.0 * scale)
            write_bench(leg, "insert", "radix_trie", "paths/1000", 240_000.0 * scale)
            write_bench(leg, "get_hit", "iradix", "paths/1000", 70_000.0 * scale)
            write_bench(leg, "get_hit", "qp_trie", "paths/1000", 15_000.0 * scale)

        json_out = os.path.join(root, "summary.json")
        code, out = run(root, extra=["--json-out", json_out])
        expect("valid multi-platform run exits 0", code == 0, out)
        expect("cross-OS iradix table includes both platforms", "`ubuntu-x86_64`" in out and "`macos-aarch64`" in out, out)
        expect("fastest contender bolded in insert and get_hit", "**120 µs**" in out and "**15 µs**" in out, out)
        expect("JSON summary written with both platforms", os.path.isfile(json_out), out)
        if os.path.isfile(json_out):
            data = json.load(open(json_out, encoding="utf-8"))
            expect(
                "JSON holds both platform groups",
                set(data["platforms"]) == {"ubuntu-x86_64", "macos-aarch64"},
                json.dumps(data),
            )

        # 2. Empty input directory fails.
        empty = tempfile.mkdtemp(prefix="ab-matrix-empty-")
        roots.append(empty)
        code, out = run(empty)
        expect("empty input dir fails", code == 1 and "no platform result" in out, out)

        # 3. Corrupt estimates.json fails.
        bad = tempfile.mkdtemp(prefix="ab-matrix-bad-")
        roots.append(bad)
        leg = os.path.join(bad, "matrix-results-ubuntu-x86_64")
        write_bench(leg, "insert", "iradix", "paths/1000", 100.0, broken=True)
        code, out = run(bad)
        expect("corrupt estimates.json fails", code == 1 and "cannot read median" in out, out)
    finally:
        for root in roots:
            shutil.rmtree(root, ignore_errors=True)

    print("selftest:", "FAILED" if failures else "ok")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--input-dir")
    parser.add_argument("--baseline", default="matrix")
    parser.add_argument("--json-out")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if not args.input_dir:
        parser.error("--input-dir is required")

    markdown, payload = build_summary(args.input_dir, args.baseline)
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
