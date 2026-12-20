#!/usr/bin/env bash
# Runs alternating ABBA Criterion benchmarks on a base revision and the
# checked-out head on the same runner, for `.github/workflows/benchmark.yml`.
#
# Usage:
#   ci/ab_bench.sh [--rounds N] [--filter REGEX] <base-rev> <work-dir>
#
# Checks `<base-rev>` out in a detached worktree inside `<work-dir>`, builds
# the common bench targets on each side in separate target directories using
# target-scoped `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` (`-C llvm-args=-align-all-functions=6`
# and `-C symbol-mangling-version=v0`), and runs `rounds` alternating pairs
# (default `rounds=2` => ABBA: base-r0, head-r0, head-r1, base-r1) into a
# shared `<work-dir>/criterion`.
#
# If `<base-rev>` lacks any bench target declared by `HEAD`, falls back
# gracefully to a head-only baseline run and records `"mode": "head-only"` in
# `<work-dir>/ab-meta.json` for `ci/ab_compare.py`.
set -euo pipefail

DEFAULT_COMPARISON_FILTER="/iradix/"

usage() {
  echo "usage: $0 [--rounds N] [--filter REGEX] <base-rev> <work-dir>" >&2
  exit 2
}

rounds="${AB_ROUNDS:-2}"
filter="${AB_FILTER:-}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --rounds)
      [ "$#" -ge 2 ] || usage
      rounds="$2"
      shift 2
      ;;
    --filter)
      [ "$#" -ge 2 ] || usage
      filter="$2"
      shift 2
      ;;
    --help|-h)
      usage
      ;;
    --)
      shift
      break
      ;;
    -*)
      echo "unknown option: $1" >&2
      usage
      ;;
    *)
      break
      ;;
  esac
done

if [ "$#" -ne 2 ]; then
  usage
fi

if ! [[ "$rounds" =~ ^[1-9][0-9]*$ ]]; then
  echo "::error::--rounds must be a positive integer, got '$rounds'" >&2
  exit 2
fi

if [ -n "$filter" ] && [[ "$filter" == -* ]]; then
  echo "::error::--filter must not start with '-', got '$filter'" >&2
  exit 2
fi

base_arg="$1"
work_arg="$2"
head_tree="$(pwd -P)"
mkdir -p "$work_arg"
work="$(cd "$work_arg" && pwd -P)"
base_rev="$(git rev-parse --verify "${base_arg}^{commit}")"
head_rev="$(git rev-parse HEAD)"
criterion_home="$work/criterion"

host_triple="$(rustc -vV | awk '/^host:/ {print $2}')"
if [ -z "$host_triple" ]; then
  echo "::error::failed to detect rustc host triple" >&2
  exit 1
fi
triple_upper="$(printf '%s' "$host_triple" | tr '[:lower:]-' '[:upper:]_')"
triple_var="CARGO_TARGET_${triple_upper}_RUSTFLAGS"

scoped_flags="${!triple_var:-}"
if [ -n "${RUSTFLAGS:-}" ]; then
  scoped_flags="${scoped_flags:+$scoped_flags }${RUSTFLAGS}"
fi
if [ "${AB_NO_ALIGN:-0}" != "1" ]; then
  case " $scoped_flags " in
    *"-align-all-functions="*) ;;
    *) scoped_flags="${scoped_flags:+$scoped_flags }-C llvm-args=-align-all-functions=6" ;;
  esac
fi
case " $scoped_flags " in
  *"symbol-mangling-version="*) ;;
  *) scoped_flags="${scoped_flags:+$scoped_flags }-C symbol-mangling-version=v0" ;;
esac

echo "ab_bench: base=${base_rev} head=${head_rev} triple=${host_triple} rounds=${rounds}"
echo "ab_bench: ${triple_var}=${scoped_flags}"

mkdir -p "$work" "$criterion_home"

existing_estimate="$(find "$criterion_home" -name 'estimates.json' -print -quit)"
if [ -n "$existing_estimate" ]; then
  echo "::error::criterion output directory '$criterion_home' already contains estimates ($existing_estimate); use a fresh work directory" >&2
  exit 1
fi

wt_parent="$(mktemp -d "$work/base-wt.XXXXXX")"
base_tree="$wt_parent/base"
wt_created=0

cleanup_worktree() {
  if [ "$wt_created" = "1" ]; then
    git -C "$head_tree" worktree remove --force "$base_tree" >/dev/null 2>&1 || true
  fi
  if [ -d "$wt_parent" ]; then
    rmdir "$wt_parent" >/dev/null 2>&1 || true
  fi
}
trap cleanup_worktree EXIT

git -C "$head_tree" worktree add --detach "$base_tree" "$base_rev"
wt_created=1

# List bench targets declared by a tree's manifest, one per line, sorted.
benches() {
  cargo metadata --no-deps --format-version 1 --manifest-path "$1/Cargo.toml" \
    | python3 -c '
import json, sys
for package in json.load(sys.stdin)["packages"]:
    for target in package["targets"]:
        if "bench" in target["kind"]:
            print(target["name"])
' | sort
}

extract_exes() {
  local build_json="$1"
  local out_json="$2"
  python3 - "$build_json" "$out_json" <<'PY'
import json, sys

exes = {}
with open(sys.argv[1], encoding="utf-8") as handle:
    for line in handle:
        line = line.strip()
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if msg.get("reason") != "compiler-artifact":
            continue
        exe = msg.get("executable")
        target = msg.get("target") or {}
        if exe and "bench" in (target.get("kind") or []):
            exes[target["name"]] = exe

with open(sys.argv[2], "w", encoding="utf-8") as out:
    json.dump(exes, out, indent=2)
PY
}

benches "$base_tree" >"$work/benches-base"
benches "$head_tree" >"$work/benches-head"

common=()
while IFS= read -r line; do
  [ -n "$line" ] && common+=("$line")
done < <(comm -12 "$work/benches-base" "$work/benches-head")

head_benches=()
while IFS= read -r line; do
  [ -n "$line" ] && head_benches+=("$line")
done <"$work/benches-head"

only_base_list=()
while IFS= read -r line; do
  [ -n "$line" ] && only_base_list+=("$line")
done < <(comm -23 "$work/benches-base" "$work/benches-head")

only_head_list=()
while IFS= read -r line; do
  [ -n "$line" ] && only_head_list+=("$line")
done < <(comm -13 "$work/benches-base" "$work/benches-head")

if [ "${#only_base_list[@]}" -gt 0 ]; then
  echo "only the base declares, so not compared: ${only_base_list[*]}"
fi
if [ "${#only_head_list[@]}" -gt 0 ]; then
  echo "only the head declares, so not compared in A/B: ${only_head_list[*]}"
fi

if [ "${#head_benches[@]}" -eq 0 ]; then
  echo "::error::head declares no bench targets" >&2
  exit 1
fi

# Run cargo bench on one side with target-scoped rustflags (`RUSTFLAGS` unset
# so host proc-macros and build scripts are never compiled with target flags).
side() {
  local name="$1"
  local target_dir="$2"
  shift 2
  local tree="$base_tree"
  if [ "$name" = "head" ]; then
    tree="$head_tree"
  fi
  (
    cd "$tree"
    env -u RUSTFLAGS \
      "${triple_var}=${scoped_flags}" \
      CARGO_TARGET_DIR="$target_dir" \
      CRITERION_HOME="$criterion_home" \
      cargo bench --target "$host_triple" "$@"
  )
}

effective_filter_for() {
  local bench="$1"
  if [ -n "$filter" ]; then
    printf '%s' "$filter"
  elif [ "$bench" = "comparison" ]; then
    printf '%s' "$DEFAULT_COMPARISON_FILTER"
  else
    printf ''
  fi
}

run_one_bench() {
  local name="$1"
  local bench="$2"
  local baseline="$3"
  local eff_filter
  eff_filter="$(effective_filter_for "$bench")"
  local args=(--bench "$bench" --)
  if [ -n "$eff_filter" ]; then
    args+=("$eff_filter")
  fi
  args+=(--noplot --quick --save-baseline "$baseline")
  side "$name" "$work/target-${name}" "${args[@]}"
}

mode="ab"
effective_rounds="$rounds"
fallback_reason=""

if [ "${#common[@]}" -eq 0 ]; then
  mode="head-only"
  effective_rounds="1"
  fallback_reason="base ${base_rev} lacks any bench target declared by head (${head_benches[*]})"
  echo "::notice::${fallback_reason}; running head-only baseline fallback"

  head_build_args=()
  for b in "${head_benches[@]}"; do
    head_build_args+=(--bench "$b")
  done

  echo "::group::build head benches (head-only fallback)"
  side head "$work/target-head" "${head_build_args[@]}" --no-run --message-format=json \
    >"$work/build-head.json"
  extract_exes "$work/build-head.json" "$work/exes-head.json"
  echo "::endgroup::"

  for bench in "${head_benches[@]}"; do
    echo "::group::${bench} head-only baseline (head-r0)"
    run_one_bench head "$bench" "head-r0"
    echo "::endgroup::"
  done
else
  common_build_args=()
  for b in "${common[@]}"; do
    common_build_args+=(--bench "$b")
  done

  echo "::group::build both sides"
  side base "$work/target-base" "${common_build_args[@]}" --no-run --message-format=json \
    >"$work/build-base.json"
  extract_exes "$work/build-base.json" "$work/exes-base.json"
  side head "$work/target-head" "${common_build_args[@]}" --no-run --message-format=json \
    >"$work/build-head.json"
  extract_exes "$work/build-head.json" "$work/exes-head.json"
  echo "::endgroup::"

  if [ -z "$filter" ]; then
    for b in "${common[@]}"; do
      if [ "$b" = "comparison" ]; then
        echo "comparison: using default filter '${DEFAULT_COMPARISON_FILTER}' (pass --filter '.*' to include third-party contenders)"
      fi
    done
  fi

  bench_idx=0
  for bench in "${common[@]}"; do
    for ((r = 0; r < rounds; r++)); do
      if [ $(((bench_idx + r) % 2)) -eq 0 ]; then
        order=(base head)
      else
        order=(head base)
      fi
      for name in "${order[@]}"; do
        baseline="${name}-r${r}"
        echo "::group::${bench} round ${r} (${name} -> ${baseline})"
        run_one_bench "$name" "$bench" "$baseline"
        echo "::endgroup::"
      done
    done
    bench_idx=$((bench_idx + 1))
  done
fi

python3 - "$work/ab-meta.json" \
  "$mode" "$base_rev" "$head_rev" "$host_triple" "$triple_var" "$scoped_flags" \
  "$effective_rounds" "$filter" "$DEFAULT_COMPARISON_FILTER" "$fallback_reason" \
  "$work/benches-base" "$work/benches-head" <<'PY'
import json, sys

(
    out_path,
    mode,
    base_rev,
    head_rev,
    host_triple,
    triple_var,
    scoped_flags,
    rounds_s,
    user_filter,
    default_cmp_filter,
    fallback_reason,
    base_benches_path,
    head_benches_path,
) = sys.argv[1:]

def read_lines(path: str) -> list[str]:
    with open(path, encoding="utf-8") as handle:
        return [line.strip() for line in handle if line.strip()]

base_b = read_lines(base_benches_path)
head_b = read_lines(head_benches_path)
base_set = set(base_b)
head_set = set(head_b)

meta = {
    "mode": mode,
    "base_rev": base_rev,
    "head_rev": head_rev,
    "host_triple": host_triple,
    "rustflags_var": triple_var,
    "rustflags": scoped_flags,
    "rounds": int(rounds_s),
    "filter": user_filter,
    "default_comparison_filter": default_cmp_filter,
    "fallback_reason": fallback_reason,
    "common": sorted(base_set & head_set),
    "only_base": sorted(base_set - head_set),
    "only_head": sorted(head_set - base_set),
}

with open(out_path, "w", encoding="utf-8") as handle:
    json.dump(meta, handle, indent=2)
    handle.write("\n")
PY
