//! Deterministic instruction and branch counting harness for `iradix` under
//! Valgrind Callgrind.
//!
//! Exercises core `iradix::unsync::Radix<u8, u64>` operations (`insert`,
//! `get_hit`, `get_miss`, `remove`, `prefix_walk`, `prefix_descendants`, and
//! `snapshot_insert`) over deterministic `random` and `paths` keysets using
//! only `std` and `iradix`, so the crate overlays cleanly onto any base commit.

use std::{collections::HashSet, hint::black_box, process};

use iradix::unsync::Radix;

const KEY_COUNT: usize = 256;
const PATHS_PER_MODULE: usize = 16;
const MODULE_COUNT: usize = KEY_COUNT / PATHS_PER_MODULE;
const SNAPSHOT_INNER: usize = 32;
const WARMUP_ITERS: usize = 8;
const SNAPSHOT_PROBE_KEY: &[u8] = b"/snapshot/insert/probe/key";

/// Deterministic SplitMix64 PRNG matching `benches/comparison.rs`.
struct SplitMix64 {
  state: u64,
}

impl SplitMix64 {
  #[inline]
  const fn new(seed: u64) -> Self {
    Self { state: seed }
  }

  #[inline]
  fn next_u64(&mut self) -> u64 {
    self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = self.state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
  }
}

fn random_keys(n: usize) -> Vec<Vec<u8>> {
  let mut rng = SplitMix64::new(0x1234_5678_9ABC_DEF0);
  let mut keys = Vec::with_capacity(n);
  let mut seen = HashSet::with_capacity(n);
  while keys.len() < n {
    let mut key = Vec::with_capacity(16);
    key.extend_from_slice(&rng.next_u64().to_le_bytes());
    key.extend_from_slice(&rng.next_u64().to_le_bytes());
    if seen.insert(key.clone()) {
      keys.push(key);
    }
  }
  keys
}

fn path_keys(n: usize) -> Vec<Vec<u8>> {
  (0..n)
    .map(|i| {
      format!(
        "/usr/local/share/app/module_{}/file_{}.rs",
        i / PATHS_PER_MODULE,
        i
      )
      .into_bytes()
    })
    .collect()
}

fn path_prefixes() -> Vec<Vec<u8>> {
  (0..MODULE_COUNT)
    .map(|m| format!("/usr/local/share/app/module_{m}/").into_bytes())
    .collect()
}

fn miss_random_keys(n: usize) -> Vec<Vec<u8>> {
  let mut rng = SplitMix64::new(0xDEAD_BEEF_CAFE_F00D);
  (0..n)
    .map(|_| {
      let mut key = Vec::with_capacity(17);
      key.push(0xFF);
      key.extend_from_slice(&rng.next_u64().to_le_bytes());
      key.extend_from_slice(&rng.next_u64().to_le_bytes());
      key
    })
    .collect()
}

fn miss_path_keys(n: usize) -> Vec<Vec<u8>> {
  (0..n)
    .map(|i| {
      format!(
        "/usr/local/share/app/module_{}/file_{}_miss.rs",
        i / PATHS_PER_MODULE,
        i + n
      )
      .into_bytes()
    })
    .collect()
}

fn build_radix(keys: &[Vec<u8>]) -> Radix<u8, u64> {
  let mut map = Radix::new();
  for (i, k) in keys.iter().enumerate() {
    map.insert(k.as_slice(), i as u64);
  }
  map
}

struct Context {
  random_keys: Vec<Vec<u8>>,
  random_misses: Vec<Vec<u8>>,
  random_map: Radix<u8, u64>,
  path_keys: Vec<Vec<u8>>,
  path_misses: Vec<Vec<u8>>,
  path_prefixes: Vec<Vec<u8>>,
  path_map: Radix<u8, u64>,
}

impl Context {
  fn new() -> Self {
    let random_keys = random_keys(KEY_COUNT);
    let random_misses = miss_random_keys(KEY_COUNT);
    let random_map = build_radix(&random_keys);

    let path_keys = path_keys(KEY_COUNT);
    let path_misses = miss_path_keys(KEY_COUNT);
    let path_prefixes = path_prefixes();
    let path_map = build_radix(&path_keys);

    Self {
      random_keys,
      random_misses,
      random_map,
      path_keys,
      path_misses,
      path_prefixes,
      path_map,
    }
  }
}

#[inline(never)]
fn row_insert_random(ctx: &Context) -> u64 {
  let map = build_radix(black_box(ctx.random_keys.as_slice()));
  let len = map.len() as u64;
  black_box(map);
  len
}

#[inline(never)]
fn row_insert_paths(ctx: &Context) -> u64 {
  let map = build_radix(black_box(ctx.path_keys.as_slice()));
  let len = map.len() as u64;
  black_box(map);
  len
}

#[inline(never)]
fn row_get_hit_random(ctx: &Context) -> u64 {
  let mut sum = 0u64;
  for k in black_box(ctx.random_keys.as_slice()) {
    sum = sum.wrapping_add(*black_box(ctx.random_map.get(k.as_slice())).unwrap());
  }
  black_box(sum)
}

#[inline(never)]
fn row_get_hit_paths(ctx: &Context) -> u64 {
  let mut sum = 0u64;
  for k in black_box(ctx.path_keys.as_slice()) {
    sum = sum.wrapping_add(*black_box(ctx.path_map.get(k.as_slice())).unwrap());
  }
  black_box(sum)
}

#[inline(never)]
fn row_get_miss_random(ctx: &Context) -> u64 {
  let mut hits = 0u64;
  for k in black_box(ctx.random_misses.as_slice()) {
    if black_box(ctx.random_map.get(k.as_slice())).is_some() {
      hits += 1;
    }
  }
  black_box(hits)
}

#[inline(never)]
fn row_get_miss_paths(ctx: &Context) -> u64 {
  let mut hits = 0u64;
  for k in black_box(ctx.path_misses.as_slice()) {
    if black_box(ctx.path_map.get(k.as_slice())).is_some() {
      hits += 1;
    }
  }
  black_box(hits)
}

#[inline(never)]
fn row_remove_random(ctx: &Context) -> u64 {
  let mut map = black_box(&ctx.random_map).clone();
  let mut sum = 0u64;
  for k in black_box(ctx.random_keys.as_slice()) {
    sum = sum.wrapping_add(black_box(map.remove(k.as_slice())).unwrap());
  }
  black_box(map);
  black_box(sum)
}

#[inline(never)]
fn row_remove_paths(ctx: &Context) -> u64 {
  let mut map = black_box(&ctx.path_map).clone();
  let mut sum = 0u64;
  for k in black_box(ctx.path_keys.as_slice()) {
    sum = sum.wrapping_add(black_box(map.remove(k.as_slice())).unwrap());
  }
  black_box(map);
  black_box(sum)
}

#[inline(never)]
fn row_prefix_walk_paths(ctx: &Context) -> u64 {
  let mut sum = 0u64;
  for prefix in black_box(ctx.path_prefixes.as_slice()) {
    for (k, v) in ctx.path_map.walk_prefix(prefix.as_slice()) {
      sum = sum
        .wrapping_add(*black_box(v))
        .wrapping_add(black_box(k.len()) as u64);
    }
  }
  black_box(sum)
}

#[inline(never)]
fn row_prefix_descendants_paths(ctx: &Context) -> u64 {
  let mut sum = 0u64;
  for prefix in black_box(ctx.path_prefixes.as_slice()) {
    for v in ctx.path_map.descendants_inclusive(prefix.as_slice()) {
      sum = sum.wrapping_add(*black_box(v));
    }
  }
  black_box(sum)
}

#[inline(never)]
fn row_snapshot_insert_paths(ctx: &Context) -> u64 {
  let mut sum = 0u64;
  for _ in 0..SNAPSHOT_INNER {
    let mut snap = black_box(&ctx.path_map).clone();
    let _ = black_box(snap.insert(black_box(SNAPSHOT_PROBE_KEY), black_box(42u64)));
    sum = sum.wrapping_add(snap.len() as u64);
    black_box(snap);
  }
  black_box(sum)
}

struct Row {
  name: &'static str,
  func: fn(&Context) -> u64,
}

const ROWS: &[Row] = &[
  Row {
    name: "insert/random",
    func: row_insert_random,
  },
  Row {
    name: "insert/paths",
    func: row_insert_paths,
  },
  Row {
    name: "get_hit/random",
    func: row_get_hit_random,
  },
  Row {
    name: "get_hit/paths",
    func: row_get_hit_paths,
  },
  Row {
    name: "get_miss/random",
    func: row_get_miss_random,
  },
  Row {
    name: "get_miss/paths",
    func: row_get_miss_paths,
  },
  Row {
    name: "remove/random",
    func: row_remove_random,
  },
  Row {
    name: "remove/paths",
    func: row_remove_paths,
  },
  Row {
    name: "prefix_walk/paths",
    func: row_prefix_walk_paths,
  },
  Row {
    name: "prefix_descendants/paths",
    func: row_prefix_descendants_paths,
  },
  Row {
    name: "snapshot_insert/paths",
    func: row_snapshot_insert_paths,
  },
];

fn check_all(ctx: &Context) {
  let value_sum = ((KEY_COUNT - 1) * KEY_COUNT / 2) as u64;
  let path_len_sum: u64 = ctx.path_keys.iter().map(|k| k.len() as u64).sum();

  let expected = |name: &str| -> u64 {
    match name {
      "insert/random" | "insert/paths" => KEY_COUNT as u64,
      "get_hit/random" | "get_hit/paths" | "remove/random" | "remove/paths" => value_sum,
      "get_miss/random" | "get_miss/paths" => 0,
      "prefix_walk/paths" => value_sum.wrapping_add(path_len_sum),
      "prefix_descendants/paths" => value_sum,
      "snapshot_insert/paths" => (SNAPSHOT_INNER * (KEY_COUNT + 1)) as u64,
      other => panic!("missing expected checksum for row `{other}`"),
    }
  };

  for row in ROWS {
    let got = (row.func)(ctx);
    let want = expected(row.name);
    if got != want {
      eprintln!(
        "check failed for `{}`: got {got}, expected {want}",
        row.name
      );
      process::exit(1);
    }
  }
  println!("check ok ({} rows)", ROWS.len());
}

fn usage() -> ! {
  eprintln!("usage: iradix-icount --list | --check | --only <row> --iterations <n>");
  process::exit(2);
}

fn main() {
  let args: Vec<String> = std::env::args().skip(1).collect();
  if args.is_empty() {
    usage();
  }

  let mut list = false;
  let mut check = false;
  let mut only: Option<String> = None;
  let mut iterations: Option<u64> = None;

  let mut i = 0;
  while i < args.len() {
    match args[i].as_str() {
      "--list" => {
        list = true;
        i += 1;
      }
      "--check" => {
        check = true;
        i += 1;
      }
      "--only" => {
        i += 1;
        if i >= args.len() {
          usage();
        }
        only = Some(args[i].clone());
        i += 1;
      }
      "--iterations" => {
        i += 1;
        if i >= args.len() {
          usage();
        }
        let Ok(parsed) = args[i].parse() else {
          usage();
        };
        iterations = Some(parsed);
        i += 1;
      }
      _ => usage(),
    }
  }

  if u8::from(list) + u8::from(check) + u8::from(only.is_some()) != 1 {
    usage();
  }

  if list {
    if iterations.is_some() {
      usage();
    }
    for row in ROWS {
      println!("{}", row.name);
    }
    return;
  }

  let ctx = Context::new();

  if check {
    if iterations.is_some() {
      usage();
    }
    check_all(&ctx);
    return;
  }

  let Some(row_name) = only else {
    usage();
  };
  let Some(iters) = iterations else {
    usage();
  };
  if iters == 0 {
    usage();
  }

  let Some(row) = ROWS.iter().find(|r| r.name == row_name) else {
    eprintln!("unknown row `{row_name}`");
    process::exit(1);
  };

  // Prime allocator caches and bins outside the counted loop so n, 2n, and 3n
  // runs observe steady-state per-iteration instruction counts.
  for _ in 0..WARMUP_ITERS {
    black_box((row.func)(black_box(&ctx)));
  }

  let mut checksum = 0u64;
  for _ in 0..iters {
    checksum = checksum.wrapping_add(black_box((row.func)(black_box(&ctx))));
  }
  black_box(checksum);
  println!("{row_name} {iters} {checksum}");
}
