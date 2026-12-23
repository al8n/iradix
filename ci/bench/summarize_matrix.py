#!/usr/bin/env python3
"""Aggregate multi-platform Criterion A/B (and A/A control) matrix artifacts.

Reads downloaded per-platform directories under `--artifacts-dir` (each holding
`machine.txt`, `ab-meta.json`, and `criterion/`), delegates statistical pairing
and A/A noise-band evaluation to `ci/bench/ab_compare.py`, prints a unified
cross-platform Markdown report for `$GITHUB_STEP_SUMMARY`, and optionally writes
combined CSV and JSON artifacts.

Python 3.9+ standard library only.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import sys
from typing import Any

# Keep imports bytecode-free so the tree never collects __pycache__ artifacts.
sys.dont_write_bytecode = True
_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

import ab_compare  # noqa: E402

PLATFORM_ORDER = (
    "ubuntu-x86_64",
    "ubuntu-aarch64",
    "macos-aarch64",
    "windows-x86_64",
    "windows-aarch64",
)
PERSISTENT_CRATES = ("iradix", "im", "imbl", "rpds")
CRATE_ORDER = (
    "iradix",
    "im",
    "imbl",
    "rpds",
    "radix_trie",
    "patricia_tree",
    "qp_trie",
    "btreemap",
)
REQUIRED_MACHINE_FIELDS = ("label", "os", "arch", "cpu", "rustc", "head")
DASH = "—"


class MatrixError(ValueError):
    """Raised when downloaded matrix artifacts are missing or inconsistent."""


def die(message: str) -> None:
    print(f"::error::summarize_matrix: {message}", file=sys.stderr)
    sys.exit(1)


def order_key(label: str) -> tuple[int, str]:
    try:
        return (PLATFORM_ORDER.index(label), label)
    except ValueError:
        return (len(PLATFORM_ORDER), label)


def crate_order_key(name: str) -> tuple[int, str]:
    try:
        return (CRATE_ORDER.index(name), name)
    except ValueError:
        return (len(CRATE_ORDER), name)


def parse_comparison_id(bench_id: str) -> tuple[str, str] | None:
    """Split `<group>/<crate>/<variant>` into `(<group>/<variant>, <crate>)`."""
    parts = bench_id.split("/", 2)
    if len(parts) != 3 or not all(parts):
        return None
    group, crate, variant = parts
    return f"{group}/{variant}", crate


def build_comparison_table(
    rows: list[dict[str, Any]],
    allowed_crates: tuple[str, ...] | None = None,
) -> dict[str, Any] | None:
    """Build per-row fastest and `iradix / fastest_other` comparison data."""
    allowed = set(allowed_crates) if allowed_crates is not None else None
    grouped: dict[str, dict[str, float]] = {}
    seen_crates: set[str] = set()
    for row in rows:
        parsed = parse_comparison_id(row["id"])
        if parsed is None:
            continue
        row_key, crate = parsed
        if allowed is not None and crate not in allowed:
            continue
        grouped.setdefault(row_key, {})[crate] = float(row["head_ns"])
        seen_crates.add(crate)

    if not grouped:
        return None

    if allowed_crates is not None:
        columns = list(allowed_crates)
    else:
        columns = sorted(seen_crates, key=crate_order_key)

    table_rows: list[dict[str, Any]] = []
    for row_key in sorted(grouped):
        entries = grouped[row_key]
        fastest_crate, fastest_ns = min(entries.items(), key=lambda kv: (kv[1], kv[0]))
        iradix_ns = entries.get("iradix")
        others = {c: ns for c, ns in entries.items() if c != "iradix"}
        other_crate: str | None = None
        other_ns: float | None = None
        ratio: float | None = None
        if iradix_ns is not None and others:
            other_crate, other_ns = min(others.items(), key=lambda kv: (kv[1], kv[0]))
            ratio = iradix_ns / other_ns
        table_rows.append(
            {
                "row": row_key,
                "times_ns": entries,
                "fastest": fastest_crate,
                "fastest_ns": fastest_ns,
                "fastest_other": other_crate,
                "fastest_other_ns": other_ns,
                "iradix_vs_fastest_other": ratio,
            }
        )

    return {"columns": columns, "rows": table_rows}


def render_comparison_table(title: str, table: dict[str, Any]) -> list[str]:
    """Render one comparison table marking the fastest crate and iradix ratio."""
    columns: list[str] = table["columns"]
    header = ["row", *(ab_compare.md_escape(c) for c in columns), "fastest", "iradix / fastest other"]
    align = ["---", *("---:" for _ in columns), "---", "---:"]
    out = [
        f"#### {title}",
        "",
        "| " + " | ".join(header) + " |",
        "|" + "|".join(align) + "|",
    ]
    for row in table["rows"]:
        cells = [f"`{ab_compare.md_escape(row['row'])}`"]
        times: dict[str, float] = row["times_ns"]
        fastest = row["fastest"]
        for crate in columns:
            if crate not in times:
                cells.append(DASH)
                continue
            val = ab_compare.duration(times[crate])
            cells.append(f"**{val}**" if crate == fastest else val)
        cells.append(f"`{ab_compare.md_escape(fastest)}`")
        ratio = row["iradix_vs_fastest_other"]
        other = row["fastest_other"]
        if ratio is None or other is None:
            cells.append(DASH)
        else:
            other_md = ab_compare.md_escape(other)
            if ratio < 1.0:
                cells.append(f"**{ratio:.2f}** ({other_md})")
            else:
                cells.append(f"{ratio:.2f} ({other_md})")
        out.append("| " + " | ".join(cells) + " |")
    return out


def read_machine(path: str) -> dict[str, str]:
    if not os.path.isfile(path):
        raise MatrixError(f"missing required metadata file `{path}`")
    info: dict[str, str] = {}
    with open(path, encoding="utf-8", errors="replace") as handle:
        for raw in handle:
            line = raw.rstrip("\r\n")
            if not line:
                continue
            if "=" not in line:
                continue
            key, val = line.split("=", 1)
            key = key.strip()
            if key and key not in info:
                info[key] = val.strip()
    missing = [f for f in REQUIRED_MACHINE_FIELDS if not info.get(f)]
    if missing:
        raise MatrixError(f"`{path}` is missing required field(s): {', '.join(missing)}")
    return info


def load_platform_dir(leg_dir: str) -> tuple[dict[str, str], dict[str, Any]]:
    machine = read_machine(os.path.join(leg_dir, "machine.txt"))
    meta_path = os.path.join(leg_dir, "ab-meta.json")
    if not os.path.isfile(meta_path):
        raise MatrixError(f"missing required `{meta_path}`")
    try:
        with open(meta_path, encoding="utf-8") as handle:
            meta = json.load(handle)
    except (OSError, ValueError) as err:
        raise MatrixError(f"cannot read `{meta_path}`: {err}") from err

    criterion_dir = os.path.join(leg_dir, "criterion")
    host = f"{machine['cpu']} ({machine['arch']})"
    try:
        evaluated = ab_compare.evaluate_ab(
            criterion_dir,
            mode=str(meta.get("mode") or "ab"),
            rounds=int(meta.get("rounds") or 2),
            base_rev=str(meta.get("base_rev") or machine.get("base") or machine["head"]),
            head_rev=str(meta.get("head_rev") or machine["head"]),
            host=host,
            label=machine["label"],
            fallback_reason=str(meta.get("fallback_reason") or ""),
        )
    except ab_compare.CompareError as err:
        raise MatrixError(f"platform `{machine['label']}`: {err}") from err
    return machine, evaluated


def summarize_matrix(
    artifacts_dir: str,
    expected: list[str] | None = None,
    allow_partial: bool = False,
) -> tuple[str, dict[str, Any], list[list[Any]]]:
    if not os.path.isdir(artifacts_dir):
        raise MatrixError(f"artifacts directory does not exist: `{artifacts_dir}`")

    discovered: dict[str, tuple[dict[str, str], dict[str, Any]]] = {}
    for entry in sorted(os.listdir(artifacts_dir)):
        leg_dir = os.path.join(artifacts_dir, entry)
        if not os.path.isdir(leg_dir):
            continue
        machine, evaluated = load_platform_dir(leg_dir)
        label = machine["label"]
        if label in discovered:
            raise MatrixError(f"duplicate platform label `{label}` in `{artifacts_dir}`")
        discovered[label] = (machine, evaluated)

    if not discovered:
        raise MatrixError(f"no platform artifact directories found under `{artifacts_dir}`")

    expected_list = list(expected or [])
    missing_labels = [lbl for lbl in expected_list if lbl not in discovered]
    if missing_labels and not allow_partial:
        raise MatrixError(f"missing expected platform artifact(s): {', '.join(missing_labels)}")

    head_shas = sorted({m["head"] for m, _ in discovered.values()})
    if len(head_shas) != 1:
        raise MatrixError(f"inconsistent head commits across platforms: {head_shas}")

    present_labels = sorted(discovered, key=order_key)
    all_labels = present_labels + [lbl for lbl in expected_list if lbl not in discovered]
    any_control = any(ev["control"] for _, ev in discovered.values())

    lines: list[str] = [
        f"## Cross-Platform Benchmark Matrix ({len(present_labels)}/{len(all_labels)} platforms)",
        "",
        f"- head: `{head_shas[0][:12]}`",
        "- absolute times do not compare across different runner CPUs; "
        "read per-platform A/B deltas and A/A bands",
    ]
    if missing_labels:
        lines.append(
            "- **partial matrix** — missing platform(s): "
            + ", ".join(f"`{lbl}`" for lbl in missing_labels)
        )

    lines += [
        "",
        "### Runners",
        "",
        "| platform | os | arch | cpu | rustc | base | mode | state |"
        + (" A/A |change| (med, p90) |" if any_control else ""),
        "|---|---|---|---|---|---|---|---|" + ("---:|" if any_control else ""),
    ]
    for lbl in all_labels:
        lbl_md = ab_compare.md_escape(lbl)
        if lbl not in discovered:
            row = f"| `{lbl_md}` | {DASH} | {DASH} | {DASH} | {DASH} | {DASH} | {DASH} | **MISSING** |"
            if any_control:
                row += f" {DASH} |"
            lines.append(row)
            continue
        m, ev = discovered[lbl]
        base_short = ev["base_rev"][:12]
        row = (
            f"| `{lbl_md}` | `{ab_compare.md_escape(m['os'])}` | `{ab_compare.md_escape(m['arch'])}` | "
            f"{ab_compare.md_escape(m['cpu'])} | `{ab_compare.md_escape(m['rustc'])}` | "
            f"`{base_short}` | `{ev['mode']}` | ok |"
        )
        if any_control:
            spread = ev["aa_spread"]
            if spread:
                row += f" {spread['median_abs_pct']:.2f}%, {spread['p90_abs_pct']:.2f}% |"
            else:
                row += f" {DASH} |"
        lines.append(row)

    # Unified cross-platform benchmark table.
    all_bench_ids = sorted(
        {r["id"] for _, ev in discovered.values() for r in ev["rows"]}
    )
    by_plat_bench: dict[str, dict[str, dict[str, Any]]] = {
        lbl: {r["id"]: r for r in ev["rows"]}
        for lbl, (_, ev) in discovered.items()
    }

    lines += ["", "### Cross-Platform Overview", ""]
    col_headers = []
    for lbl in all_labels:
        lbl_md = ab_compare.md_escape(lbl)
        if lbl in discovered:
            cpu = ab_compare.md_escape(discovered[lbl][0]["cpu"])
            col_headers.append(f"`{lbl_md}`<br>{cpu}")
        else:
            col_headers.append(f"`{lbl_md}`<br>MISSING")
    lines.append("| benchmark | " + " | ".join(col_headers) + " |")
    lines.append("|---|" + "|".join("---:" for _ in all_labels) + "|")

    for bench_id in all_bench_ids:
        cells = [f"`{ab_compare.md_escape(bench_id)}`"]
        for lbl in all_labels:
            if lbl not in discovered or bench_id not in by_plat_bench[lbl]:
                cells.append(DASH)
                continue
            r = by_plat_bench[lbl][bench_id]
            ev = discovered[lbl][1]
            head_str = ab_compare.duration(r["head_ns"])
            if ev["mode"] == "head-only":
                cells.append(head_str)
            elif ev["control"]:
                verdict = r["verdict"]
                tag = f"**{verdict}**" if verdict == "moved" else verdict
                cells.append(f"{head_str} ({r['ab_change_pct']:+.1f}%, {tag})")
            else:
                cells.append(f"{head_str} ({r['ratio'] - 1.0:+.1%})")
        lines.append("| " + " | ".join(cells) + " |")

    # Per-platform comparison tables (persistent only, then all) and detailed sections.
    csv_rows: list[list[Any]] = []
    json_platforms: dict[str, Any] = {}
    for lbl in present_labels:
        m, ev = discovered[lbl]
        persistent_table = build_comparison_table(ev["rows"], PERSISTENT_CRATES)
        all_table = build_comparison_table(ev["rows"], None)
        lbl_md = ab_compare.md_escape(lbl)
        cpu_md = ab_compare.md_escape(m["cpu"])
        if persistent_table is not None:
            lines += [
                "",
                *render_comparison_table(
                    f"Persistent structures (`{lbl_md}`, {cpu_md})",
                    persistent_table,
                ),
            ]
        if all_table is not None:
            lines += [
                "",
                *render_comparison_table(
                    f"All structures (`{lbl_md}`, {cpu_md})",
                    all_table,
                ),
            ]
        lines += ["", ab_compare.render_markdown(ev, heading_level="###").rstrip()]
        csv_rows.extend(ab_compare.iter_csv_rows(ev))
        json_platforms[lbl] = {
            "machine": m,
            "evaluation": ev,
            "comparison_tables": {
                "persistent": persistent_table,
                "all": all_table,
            },
        }

    payload: dict[str, Any] = {
        "head_rev": head_shas[0],
        "expected": expected_list,
        "missing": missing_labels,
        "platforms": json_platforms,
    }
    return "\n".join(lines) + "\n", payload, csv_rows


def selftest() -> int:
    """Verify multi-platform aggregation, control summaries, missing-platform handling, and refusals."""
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

    def write_est(crit_dir: str, full_id: str, baseline: str, ns: float, broken: bool = False) -> None:
        bdir = os.path.join(crit_dir, *full_id.split("/"), baseline)
        os.makedirs(bdir, exist_ok=True)
        with open(os.path.join(bdir, "estimates.json"), "w", encoding="utf-8") as handle:
            if broken:
                handle.write("{")
            else:
                json.dump({"median": {"point_estimate": ns}}, handle)
        with open(os.path.join(bdir, "benchmark.json"), "w", encoding="utf-8") as handle:
            json.dump({"full_id": full_id}, handle)

    def make_leg(
        parent: str,
        label: str,
        os_name: str,
        arch: str,
        cpu: str,
        head_sha: str,
        base_sha: str,
        *,
        control: bool = False,
        broken: bool = False,
    ) -> None:
        leg = os.path.join(parent, f"matrix-bench-{label}")
        os.makedirs(leg, exist_ok=True)
        with open(os.path.join(leg, "machine.txt"), "w", encoding="utf-8") as handle:
            handle.write(
                f"label={label}\nos={os_name}\narch={arch}\ncpu={cpu}\n"
                f"rustc=rustc 1.90.0\nhead={head_sha}\nbase={base_sha}\n"
            )
        with open(os.path.join(leg, "ab-meta.json"), "w", encoding="utf-8") as handle:
            json.dump(
                {
                    "mode": "ab-control" if control else "ab",
                    "control": control,
                    "rounds": 2,
                    "base_rev": base_sha,
                    "head_rev": head_sha,
                },
                handle,
            )
        crit = os.path.join(leg, "criterion")
        if control:
            for r in (1, 2):
                write_est(crit, "version", f"base_r{r}", 100.0, broken=broken and r == 1)
                write_est(crit, "version", f"head1_r{r}", 85.0)
                write_est(crit, "version", f"head2_r{r}", 85.5)
        else:
            for r in (1, 2):
                write_est(crit, "version", f"base_r{r}", 100.0, broken=broken and r == 1)
                write_est(crit, "version", f"head_r{r}", 90.0)

    def run_cli(extra: list[str]) -> tuple[int, str]:
        proc = subprocess.run(
            [sys.executable, "-B", os.path.abspath(__file__), *extra],
            capture_output=True,
            text=True,
        )
        return proc.returncode, proc.stdout + proc.stderr

    roots: list[str] = []
    try:
        # 1. Valid multi-platform ABBA aggregation.
        root = tempfile.mkdtemp(prefix="summarize-matrix-selftest-")
        roots.append(root)
        make_leg(root, "ubuntu-x86_64", "Linux", "x86_64", "EPYC", "h" * 12, "b" * 12)
        make_leg(root, "macos-aarch64", "macOS", "arm64", "Apple M1", "h" * 12, "b" * 12)
        csv_out = os.path.join(root, "summary.csv")
        json_out = os.path.join(root, "summary.json")
        code, out = run_cli(
            [
                "--artifacts-dir",
                root,
                "--expect",
                "ubuntu-x86_64",
                "macos-aarch64",
                "--csv",
                csv_out,
                "--json-out",
                json_out,
            ]
        )
        expect("valid 2-platform ABBA summary exits 0", code == 0, out)
        expect("cross-platform table includes both platforms", "`ubuntu-x86_64`" in out and "`macos-aarch64`" in out, out)
        expect("CSV and JSON outputs written", os.path.isfile(csv_out) and os.path.isfile(json_out))

        # 2. Controlled A/B + A/A across platforms.
        root_ctl = tempfile.mkdtemp(prefix="summarize-matrix-ctl-")
        roots.append(root_ctl)
        make_leg(root_ctl, "ubuntu-x86_64", "Linux", "x86_64", "EPYC", "h" * 12, "b" * 12, control=True)
        make_leg(root_ctl, "windows-aarch64", "Windows", "arm64", "Snapdragon", "h" * 12, "b" * 12, control=True)
        code, out = run_cli(["--artifacts-dir", root_ctl])
        expect("controlled matrix summary renders A/A noise and moved verdict", code == 0 and "**moved**" in out and "A/A |change|" in out, out)

        # 3. Missing expected platform fails strictly, succeeds with --allow-partial.
        code, out = run_cli(
            [
                "--artifacts-dir",
                root,
                "--expect",
                "ubuntu-x86_64",
                "macos-aarch64",
                "windows-x86_64",
            ]
        )
        expect("missing expected platform fails without --allow-partial", code == 1 and "windows-x86_64" in out, out)
        code, out = run_cli(
            [
                "--artifacts-dir",
                root,
                "--expect",
                "ubuntu-x86_64",
                "macos-aarch64",
                "windows-x86_64",
                "--allow-partial",
            ]
        )
        expect("missing expected platform renders MISSING with --allow-partial", code == 0 and "**MISSING**" in out, out)

        # 4. Mismatched head SHAs fail.
        root_sha = tempfile.mkdtemp(prefix="summarize-matrix-sha-")
        roots.append(root_sha)
        make_leg(root_sha, "ubuntu-x86_64", "Linux", "x86_64", "EPYC", "a" * 12, "b" * 12)
        make_leg(root_sha, "macos-aarch64", "macOS", "arm64", "Apple M1", "c" * 12, "b" * 12)
        code, out = run_cli(["--artifacts-dir", root_sha])
        expect("inconsistent head SHAs fail", code == 1 and "inconsistent head commits" in out, out)

        # 5. Corrupt estimates.json fails.
        root_bad = tempfile.mkdtemp(prefix="summarize-matrix-bad-")
        roots.append(root_bad)
        make_leg(root_bad, "ubuntu-x86_64", "Linux", "x86_64", "EPYC", "h" * 12, "b" * 12, broken=True)
        code, out = run_cli(["--artifacts-dir", root_bad])
        expect("corrupt estimates.json fails", code == 1 and "cannot read" in out, out)

        # 6. Per-CPU persistent and all-structures comparison tables.
        root_cmp = tempfile.mkdtemp(prefix="summarize-matrix-cmp-")
        roots.append(root_cmp)
        leg_dir = os.path.join(root_cmp, "matrix-bench-ubuntu-x86_64")
        os.makedirs(leg_dir, exist_ok=True)
        with open(os.path.join(leg_dir, "machine.txt"), "w", encoding="utf-8") as handle:
            handle.write(
                "label=ubuntu-x86_64\nos=Linux\narch=x86_64\ncpu=EPYC 7763\n"
                "rustc=rustc 1.100.1\nhead=" + "h" * 12 + "\nbase=" + "h" * 12 + "\n"
            )
        with open(os.path.join(leg_dir, "ab-meta.json"), "w", encoding="utf-8") as handle:
            json.dump(
                {
                    "mode": "ab",
                    "control": False,
                    "rounds": 2,
                    "base_rev": "h" * 12,
                    "head_rev": "h" * 12,
                },
                handle,
            )
        crit_cmp = os.path.join(leg_dir, "criterion")
        sample_rows = [
            ("get_hit/iradix/paths/1000", 50.0),
            ("get_hit/im/paths/1000", 120.0),
            ("get_hit/imbl/paths/1000", 100.0),
            ("get_hit/rpds/paths/1000", 150.0),
            ("get_hit/qp_trie/paths/1000", 20.0),
            ("get_hit/btreemap/paths/1000", 60.0),
            ("get_hit_str/iradix/paths/1000", 80.0),
        ]
        for full_id, ns in sample_rows:
            for r in (1, 2):
                write_est(crit_cmp, full_id, f"base_r{r}", ns)
                write_est(crit_cmp, full_id, f"head_r{r}", ns)
        cmp_json = os.path.join(root_cmp, "cmp.json")
        code, out = run_cli(["--artifacts-dir", root_cmp, "--json-out", cmp_json])
        expect("comparison tables run exits 0", code == 0, out)
        expect(
            "persistent table header and ratio rendered",
            "#### Persistent structures (`ubuntu-x86_64`, EPYC 7763)" in out
            and "| `get_hit/paths/1000` | **50 ns** | 120 ns | 100 ns | 150 ns | `iradix` | **0.50** (imbl) |" in out,
            out,
        )
        expect(
            "all-structures table header and ratio rendered",
            "#### All structures (`ubuntu-x86_64`, EPYC 7763)" in out
            and "| `get_hit/paths/1000` | 50 ns | 120 ns | 100 ns | 150 ns | **20 ns** | 60 ns | `qp_trie` | 2.50 (qp_trie) |" in out,
            out,
        )
        expect(
            "single-crate row renders dash for ratio",
            "| `get_hit_str/paths/1000` | **80 ns** | — | — | — | `iradix` | — |" in out,
            out,
        )
        if os.path.isfile(cmp_json):
            with open(cmp_json, encoding="utf-8") as handle:
                cmp_payload = json.load(handle)
            tables = cmp_payload["platforms"]["ubuntu-x86_64"]["comparison_tables"]
            p_row = tables["persistent"]["rows"][0]
            a_row = tables["all"]["rows"][0]
            expect(
                "JSON comparison_tables match persistent and all winners",
                tables["persistent"]["columns"] == ["iradix", "im", "imbl", "rpds"]
                and p_row["fastest"] == "iradix"
                and p_row["fastest_other"] == "imbl"
                and abs(p_row["iradix_vs_fastest_other"] - 0.5) < 1e-9
                and a_row["fastest"] == "qp_trie"
                and a_row["fastest_other"] == "qp_trie"
                and abs(a_row["iradix_vs_fastest_other"] - 2.5) < 1e-9,
                json.dumps(tables),
            )
    finally:
        for r in roots:
            shutil.rmtree(r, ignore_errors=True)

    print("selftest:", "FAILED" if failures else "ok")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--artifacts-dir")
    parser.add_argument("--expect", nargs="*", default=[])
    parser.add_argument("--allow-partial", action="store_true")
    parser.add_argument("--csv")
    parser.add_argument("--json-out")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if not args.artifacts_dir:
        parser.error("--artifacts-dir is required")

    try:
        markdown, payload, csv_rows = summarize_matrix(
            args.artifacts_dir,
            expected=args.expect,
            allow_partial=args.allow_partial,
        )
    except MatrixError as err:
        die(str(err))

    if args.csv:
        out_dir = os.path.dirname(os.path.abspath(args.csv))
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)
        with open(args.csv, "w", newline="", encoding="utf-8") as handle:
            writer = csv.writer(handle)
            writer.writerow(ab_compare.CSV_HEADER)
            writer.writerows(csv_rows)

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
