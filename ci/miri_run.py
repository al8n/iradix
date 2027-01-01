#!/usr/bin/env python3
"""Run `cargo miri test` targets in parallel across all available CPU cores.

Usage:
  python3 ci/miri_run.py --package iradix --target <triple>
  python3 ci/miri_run.py --selftest

Pre-compiles `--lib --tests` once with `--no-run`, lists every test in `--lib`
and every `--test` target via `-- --list --format terse`, executes chunks in
parallel across `os.cpu_count()` workers, and verifies every listed test ran
with zero failures.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import math
import os
import re
import subprocess
import sys
import time

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
RUNNING_RE = re.compile(r"^running (\d+) tests?$", re.MULTILINE)
RESULT_RE = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
    re.MULTILINE,
)

# Heaviest test binaries first (Longest Processing Time scheduling).
DEFAULT_HEAVY_ORDER = (
    "lib",
    "allocator",
    "arena",
    "deep",
)

# Heaviest unit tests in `lib`, scheduled first as single-test batches so they
# start at t=0 on separate cores and never sit in a serial straggler tail.
PRIORITY_LIB_TESTS = (
    "node::tests::failures::an_edit_that_unwinds_changes_nothing",
    "node::tests::failures::an_edit_is_right_when_the_last_snapshot_goes_on_the_way",
    "node::tests::failures::an_edit_without_room_changes_nothing",
    "node::block::tests::a_node_of_bytes_can_have_every_byte",
    "node::tests::teardown::an_unwinding_destructor_stops_no_other",
    "unsync::tests::snapshot_isolation",
    "node::tests::cursors::both_ends_meet_among_values_without_a_size",
    "node::tests::failures::a_key_type_that_lies_breaks_nothing",
)

# Prefixes in `lib` whose tests always run with batch size 1 so unwind,
# teardown, and node-level tests parallelize cleanly across all cores.
SINGLE_LIB_PREFIXES = (
    "node::tests::",
    "node::block::tests::",
    "unsync::tests::snapshot_isolation",
)


def parse_terse_list(stdout: str) -> list[str]:
    clean = ANSI_RE.sub("", stdout)
    tests: list[str] = []
    for line in clean.splitlines():
        if line.endswith(": test"):
            tests.append(line[: -len(": test")])
    tests.sort()
    if len(tests) != len(set(tests)):
        raise ValueError("duplicate test names in --list output")
    return tests


def parse_batch_output(stdout: str, expected_count: int) -> tuple[int, int]:
    """Return (passed, ignored) or raise ValueError on any count/status mismatch."""
    clean = ANSI_RE.sub("", stdout)
    running_matches = RUNNING_RE.findall(clean)
    if len(running_matches) != 1:
        raise ValueError(
            f"expected 1 'running N test(s)' line, found {len(running_matches)}"
        )
    running = int(running_matches[0])
    if running != expected_count:
        raise ValueError(f"expected running {expected_count} test(s), got {running}")

    result_matches = RESULT_RE.findall(clean)
    if len(result_matches) != 1:
        raise ValueError(
            f"expected 1 'test result:' line, found {len(result_matches)}"
        )
    status, passed_s, failed_s, ignored_s = result_matches[0]
    passed, failed, ignored = int(passed_s), int(failed_s), int(ignored_s)
    if status != "ok" or failed != 0:
        raise ValueError(f"test result reported status={status} failed={failed}")
    if passed + ignored != expected_count:
        raise ValueError(
            f"expected passed+ignored == {expected_count}, got {passed}+{ignored}"
        )
    return passed, ignored


def chunk_lib_tests(tests: list[str], workers: int) -> list[list[str]]:
    """Split `lib` tests with LPT priority and size=1 for heavy/node tests."""
    if not tests:
        return []

    test_set = set(tests)
    seen: set[str] = set()
    batches: list[list[str]] = []

    for name in PRIORITY_LIB_TESTS:
        if name in test_set and name not in seen:
            batches.append([name])
            seen.add(name)

    remaining_fast: list[str] = []
    for name in tests:
        if name in seen:
            continue
        if any(name.startswith(prefix) for prefix in SINGLE_LIB_PREFIXES):
            batches.append([name])
            seen.add(name)
        else:
            remaining_fast.append(name)

    if remaining_fast:
        size = max(1, min(4, math.ceil(len(remaining_fast) / (workers * 3))))
        for i in range(0, len(remaining_fast), size):
            batches.append(remaining_fast[i : i + size])

    return batches


def chunk_tests(name: str, tests: list[str], workers: int) -> list[list[str]]:
    """Split one binary's tests into balanced batches for the worker pool."""
    n = len(tests)
    if n == 0:
        return []
    if name == "lib":
        return chunk_lib_tests(tests, workers)
    if n <= 4:
        size = 1
    else:
        size = max(2, min(4, math.ceil(n / (workers * 2))))
    return [tests[i : i + size] for i in range(0, n, size)]


def order_binaries(
    binaries: list[tuple[str, list[str]]], heavy_order: tuple[str, ...]
) -> list[tuple[str, list[str]]]:
    rank = {name: idx for idx, name in enumerate(heavy_order)}
    return sorted(
        binaries,
        key=lambda item: (0, rank[item[0]]) if item[0] in rank else (1, item[0]),
    )


def discover_all_binaries(package: str) -> list[tuple[str, list[str]]]:
    proc = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo metadata failed:\n{proc.stdout}{proc.stderr}")
    meta = json.loads(proc.stdout)
    pkgs = [p for p in meta["packages"] if p["name"] == package]
    if len(pkgs) != 1:
        raise RuntimeError(
            f"expected 1 package named '{package}', found {len(pkgs)}"
        )
    pkg = pkgs[0]
    binaries: list[tuple[str, list[str]]] = []
    for target in pkg["targets"]:
        kinds = set(target.get("kind", []))
        if "lib" in kinds and target.get("test", True):
            binaries.append(("lib", ["--lib"]))
        elif "test" in kinds:
            binaries.append((target["name"], ["--test", target["name"]]))
    if not binaries:
        raise RuntimeError(f"package '{package}' has no lib or test targets")
    return binaries


def base_cmd(package: str, target: str, extra: list[str]) -> list[str]:
    return ["cargo", "miri", "test", "-p", package, "--target", target, *extra]


def list_binary_tests(
    package: str, target: str, name: str, bin_flags: list[str]
) -> tuple[str, list[str]]:
    cmd = base_cmd(package, target, [*bin_flags, "--", "--list", "--format", "terse"])
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"listing tests for {name} failed (exit {proc.returncode}):\n"
            f"{proc.stdout}{proc.stderr}"
        )
    return name, parse_terse_list(proc.stdout)


def run_batch(
    package: str,
    target: str,
    name: str,
    bin_flags: list[str],
    batch: list[str],
) -> tuple[str, list[str], int, int, float, str | None]:
    t0 = time.monotonic()
    cmd = base_cmd(package, target, [*bin_flags, "--", "--exact", *batch])
    proc = subprocess.run(cmd, capture_output=True, text=True)
    elapsed = time.monotonic() - t0
    if proc.returncode != 0:
        return (
            name,
            batch,
            0,
            0,
            elapsed,
            f"exit {proc.returncode}\n{proc.stdout}{proc.stderr}",
        )
    try:
        passed, ignored = parse_batch_output(proc.stdout, len(batch))
    except ValueError as err:
        return (
            name,
            batch,
            0,
            0,
            elapsed,
            f"verification error: {err}\n{proc.stdout}{proc.stderr}",
        )
    return name, batch, passed, ignored, elapsed, None


def run_suite(args: argparse.Namespace) -> int:
    workers = args.workers if args.workers is not None else (os.cpu_count() or 1)
    workers = max(1, workers)

    binaries = order_binaries(discover_all_binaries(args.package), DEFAULT_HEAVY_ORDER)

    t_start = time.monotonic()
    print(
        f"miri_run: package={args.package} target={args.target} "
        f"binaries={len(binaries)} workers={workers}",
        flush=True,
    )

    # Pre-compile `--lib --tests` once before spawning parallel Miri workers.
    # Examples have no unit tests and benches use `harness = false`.
    compile_cmd = base_cmd(args.package, args.target, ["--lib", "--tests", "--no-run"])
    proc = subprocess.run(compile_cmd)
    if proc.returncode != 0:
        print(
            f"::error::pre-compile failed (exit {proc.returncode}): {' '.join(compile_cmd)}",
            file=sys.stderr,
        )
        return 1

    # List tests in every binary in parallel.
    listed: dict[str, list[str]] = {}
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = [
            pool.submit(list_binary_tests, args.package, args.target, name, flags)
            for name, flags in binaries
        ]
        for fut in as_completed(futs):
            name, tests = fut.result()
            listed[name] = tests

    total_listed = sum(len(t) for t in listed.values())
    print(
        f"miri_run: discovered {total_listed} test(s) across {len(binaries)} target(s)",
        flush=True,
    )
    if total_listed == 0:
        print("::error::miri_run discovered 0 tests", file=sys.stderr)
        return 1

    work_items: list[tuple[str, list[str], list[str]]] = []
    for name, flags in binaries:
        tests = listed[name]
        batches = chunk_tests(name, tests, workers)
        scheduled = [t for batch in batches for t in batch]
        if len(scheduled) != len(tests) or set(scheduled) != set(tests):
            print(
                f"::error::miri_run internal scheduling mismatch for {name}",
                file=sys.stderr,
            )
            return 1
        for batch in batches:
            work_items.append((name, flags, batch))

    print(
        f"miri_run: scheduled {len(work_items)} batch(es) across {workers} worker(s)",
        flush=True,
    )

    passed_by_bin: dict[str, int] = {name: 0 for name, _ in binaries}
    ignored_by_bin: dict[str, int] = {name: 0 for name, _ in binaries}
    failures: list[tuple[str, list[str], str]] = []

    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = [
            pool.submit(run_batch, args.package, args.target, name, flags, batch)
            for name, flags, batch in work_items
        ]
        for fut in as_completed(futs):
            name, batch, passed, ignored, elapsed, err = fut.result()
            if err is not None:
                failures.append((name, batch, err))
                print(
                    f"[FAIL] {name} ({len(batch)} test(s), {elapsed:.1f}s): {', '.join(batch)}",
                    flush=True,
                )
            else:
                passed_by_bin[name] += passed
                ignored_by_bin[name] += ignored
                if len(batch) == 1:
                    print(
                        f"[ok]   {name}::{batch[0]} ({passed} passed, {ignored} ignored, {elapsed:.1f}s)",
                        flush=True,
                    )
                elif elapsed >= 30.0:
                    print(
                        f"[ok]   {name} ({passed} passed, {ignored} ignored, {elapsed:.1f}s): {', '.join(batch)}",
                        flush=True,
                    )
                else:
                    print(
                        f"[ok]   {name} ({passed} passed, {ignored} ignored, {elapsed:.1f}s)",
                        flush=True,
                    )

    total_elapsed = time.monotonic() - t_start
    print(f"\n=== miri_run summary ({args.target}, {total_elapsed:.1f}s) ===")
    verification_errors: list[str] = []
    total_passed = 0
    total_ignored = 0
    for name, _ in binaries:
        p = passed_by_bin[name]
        i = ignored_by_bin[name]
        exp = len(listed[name])
        total_passed += p
        total_ignored += i
        print(f"  {name}: {p} passed, {i} ignored (expected {exp})")
        if not failures and p + i != exp:
            verification_errors.append(
                f"{name}: ran {p + i} tests, expected {exp}"
            )

    if not failures and total_passed < 1:
        verification_errors.append("total passed tests is 0")

    if failures:
        print(f"\n=== {len(failures)} failing batch(es) ===", file=sys.stderr)
        for name, batch, err in failures:
            print(f"\n--- FAIL {name}: {', '.join(batch)} ---\n{err}", file=sys.stderr)
        return 1

    if verification_errors:
        for msg in verification_errors:
            print(f"::error::miri_run verification failed: {msg}", file=sys.stderr)
        return 1

    print(
        f"miri_run: ok ({total_passed} passed, {total_ignored} ignored in {total_elapsed:.1f}s)"
    )
    return 0


def selftest() -> int:
    # 1. Terse list parsing ignores benchmarks and sorts cleanly.
    parsed = parse_terse_list("b::two: test\na::one: test\nc::bench: benchmark\n")
    assert parsed == ["a::one", "b::two"], parsed
    try:
        parse_terse_list("x: test\nx: test\n")
        raise AssertionError("expected ValueError on duplicate test name")
    except ValueError:
        pass

    # 2. Batch output verification catches status and count mismatches.
    assert parse_batch_output(
        "running 2 tests\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out;\n",
        2,
    ) == (2, 0)
    assert parse_batch_output(
        "running 1 test\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 5 filtered out;\n",
        1,
    ) == (0, 1)
    for bad in (
        "running 2 tests\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n",
        "running 2 tests\ntest result: FAILED. 1 passed; 1 failed; 0 ignored;\n",
        "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored;\n",
    ):
        try:
            parse_batch_output(bad, 2)
            raise AssertionError(f"expected ValueError for: {bad!r}")
        except ValueError:
            pass

    # 3. `lib` chunking places priority tests first at size=1 and preserves all tests.
    sample_lib = sorted(
        [
            "key::tests::a",
            "key::tests::b",
            "key::tests::c",
            "key::tests::d",
            "key::tests::e",
            "node::tests::failures::an_edit_without_room_changes_nothing",
            "node::tests::failures::an_edit_that_unwinds_changes_nothing",
            "node::tests::failures::an_edit_is_right_when_the_last_snapshot_goes_on_the_way",
            "node::tests::failures::extra_failure_test",
            "node::tests::teardown::an_unwinding_destructor_stops_no_other",
            "node::block::tests::a_node_of_bytes_can_have_every_byte",
            "unsync::tests::snapshot_isolation",
        ]
    )
    lib_batches = chunk_tests("lib", sample_lib, workers=4)
    assert lib_batches[0] == [
        "node::tests::failures::an_edit_that_unwinds_changes_nothing"
    ]
    assert lib_batches[1] == [
        "node::tests::failures::an_edit_is_right_when_the_last_snapshot_goes_on_the_way"
    ]
    assert lib_batches[2] == [
        "node::tests::failures::an_edit_without_room_changes_nothing"
    ]
    assert ["node::tests::failures::extra_failure_test"] in lib_batches
    flat_lib = [x for batch in lib_batches for x in batch]
    assert sorted(flat_lib) == sample_lib and len(flat_lib) == len(sample_lib)

    # 4. Integration binary chunking preserves every element exactly once.
    for n in (0, 1, 3, 4, 14, 27, 40):
        items = [f"t{i}" for i in range(n)]
        chunks = chunk_tests("allocator", items, workers=4)
        assert [x for c in chunks for x in c] == items

    # 5. Binary ordering places heavy targets first.
    ordered = order_binaries(
        [("deep", []), ("lib", []), ("arena", []), ("allocator", [])],
        DEFAULT_HEAVY_ORDER,
    )
    assert [name for name, _ in ordered] == ["lib", "allocator", "arena", "deep"]

    print("miri_run selftest: all checks passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--package", default="iradix")
    parser.add_argument("--target")
    parser.add_argument("--workers", type=int)
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if not args.target:
        parser.error("--target is required")
    return run_suite(args)


if __name__ == "__main__":
    sys.exit(main())
