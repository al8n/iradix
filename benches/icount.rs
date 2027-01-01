//! Deterministic instruction-count and zero-noise allocation benchmark driver for `iradix`.
//!
//! Exercises core `iradix::unsync::Radix<u8, u64>` operations (`insert`, `get_hit`, `get_miss`,
//! `remove`, `iter`, `range_10`, `prefix_walk`, `prefix_descendants`, and `snapshot_insert`) over
//! deterministic `random` and `paths` keysets for `ci/bench/icount_run.py` under Valgrind Callgrind
//! (two-point `k1`/`k2` iteration differencing) and for exact zero-noise allocation counting.
//!
//! The rows `segments`, `str` and `arc` take the same paths as a sequence of `String`s, as a `str`,
//! and with an `Arc` for a value. The rows `uuid` and `hash32` exercise 36-byte UUID strings and
//! 32-byte random hashes across `insert`, `get_hit`, `remove`, and in-place `upsert_with` updates
//! on boxed values.

#[cfg(not(miri))]
mod driver {
  use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::{Cell, RefCell},
    collections::BTreeSet,
    env,
    hint::black_box,
    ops::Bound,
    process,
    sync::{
      Arc,
      atomic::{AtomicBool, Ordering},
    },
  };

  use iradix::{BorrowedKey, Scratch, Utf8, sync::Radix as SyncRadix, unsync::Radix};

  const KEY_COUNT: usize = 256;
  const PATHS_PER_MODULE: usize = 16;
  const MODULE_COUNT: usize = KEY_COUNT / PATHS_PER_MODULE;
  const SNAPSHOT_INNER: usize = 32;
  const SMALL_INNER: usize = 32;
  const WARMUP_ITERS: usize = 8;
  const ROOT_PREFIX: &[u8] = b"/usr/local/share/app/";
  const ROOT_PREFIX_VALUE: u64 = 20_000;
  const CHANGED_MODULE: usize = 3;
  const SNAPSHOT_PROBE_KEY: &[u8] = b"/snapshot/insert/probe/key";
  const SNAPSHOT_PROBE_SEGMENTS: &[&str] = &["", "snapshot", "insert", "probe", "key"];

  /// Disables thread-local bookkeeping outside `--alloc` measurement windows so Callgrind runs pay
  /// only a single relaxed atomic load on allocations and never touch TLS.
  static COUNTING_ACTIVE: AtomicBool = AtomicBool::new(false);

  thread_local! {
    static ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
    static ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
    static LIVE_BYTES: Cell<usize> = const { Cell::new(0) };
    static PEAK_BYTES: Cell<usize> = const { Cell::new(0) };
  }

  struct CountingAllocator;

  // SAFETY: Every method forwards directly to `std::alloc::System` with identical arguments,
  // upholding `GlobalAlloc`'s contract exactly as `System` does. Bookkeeping runs only while
  // `COUNTING_ACTIVE` is true and accesses `const`-initialized `Cell` thread-locals via `try_with`,
  // never allocating or re-entering the global allocator.
  unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
      // SAFETY: Caller upholds `GlobalAlloc::alloc`'s contract, forwarded verbatim to `System`.
      let ptr = unsafe { System.alloc(layout) };
      if !ptr.is_null() && COUNTING_ACTIVE.load(Ordering::Relaxed) {
        record_alloc(layout.size());
      }
      ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
      // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed`'s contract, forwarded verbatim to
      // `System`.
      let ptr = unsafe { System.alloc_zeroed(layout) };
      if !ptr.is_null() && COUNTING_ACTIVE.load(Ordering::Relaxed) {
        record_alloc(layout.size());
      }
      ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
      // SAFETY: Caller upholds `GlobalAlloc::realloc`'s contract (`ptr` originated from `System`
      // with `layout`), forwarded verbatim to `System`.
      let out = unsafe { System.realloc(ptr, layout, new_size) };
      if !out.is_null() && COUNTING_ACTIVE.load(Ordering::Relaxed) {
        record_realloc(layout.size(), new_size);
      }
      out
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
      if COUNTING_ACTIVE.load(Ordering::Relaxed) {
        record_dealloc(layout.size());
      }
      // SAFETY: Caller upholds `GlobalAlloc::dealloc`'s contract (`ptr` originated from `System`
      // with `layout`), forwarded verbatim to `System`.
      unsafe { System.dealloc(ptr, layout) }
    }
  }

  #[global_allocator]
  static ALLOCATOR: CountingAllocator = CountingAllocator;

  fn record_alloc(size: usize) {
    let _ = ALLOC_COUNT.try_with(|c| c.set(c.get().saturating_add(1)));
    let _ = ALLOC_BYTES.try_with(|b| b.set(b.get().saturating_add(size)));
    let _ = LIVE_BYTES.try_with(|live| {
      let now = live.get().saturating_add(size);
      live.set(now);
      let _ = PEAK_BYTES.try_with(|peak| {
        if now > peak.get() {
          peak.set(now);
        }
      });
    });
  }

  fn record_realloc(old_size: usize, new_size: usize) {
    let _ = ALLOC_COUNT.try_with(|c| c.set(c.get().saturating_add(1)));
    let _ = ALLOC_BYTES.try_with(|b| b.set(b.get().saturating_add(new_size)));
    let _ = LIVE_BYTES.try_with(|live| {
      let now = if new_size >= old_size {
        live.get().saturating_add(new_size - old_size)
      } else {
        live.get().saturating_sub(old_size - new_size)
      };
      live.set(now);
      let _ = PEAK_BYTES.try_with(|peak| {
        if now > peak.get() {
          peak.set(now);
        }
      });
    });
  }

  fn record_dealloc(size: usize) {
    let _ = LIVE_BYTES.try_with(|live| live.set(live.get().saturating_sub(size)));
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  struct AllocStats {
    alloc_count: usize,
    alloc_bytes: usize,
    peak_bytes: usize,
  }

  struct CountingGuard;

  impl Drop for CountingGuard {
    fn drop(&mut self) {
      COUNTING_ACTIVE.store(false, Ordering::Relaxed);
    }
  }

  fn measure_alloc(body: impl FnOnce() -> u64) -> (u64, AllocStats) {
    ALLOC_COUNT.with(|c| c.set(0));
    ALLOC_BYTES.with(|b| b.set(0));
    LIVE_BYTES.with(|l| l.set(0));
    PEAK_BYTES.with(|p| p.set(0));

    COUNTING_ACTIVE.store(true, Ordering::Relaxed);
    let guard = CountingGuard;
    let checksum = black_box(body());
    drop(guard);

    let stats = AllocStats {
      alloc_count: ALLOC_COUNT.with(Cell::get),
      alloc_bytes: ALLOC_BYTES.with(Cell::get),
      peak_bytes: PEAK_BYTES.with(Cell::get),
    };
    (checksum, stats)
  }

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
    let mut seen = BTreeSet::new();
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

  fn uuid_keys(n: usize) -> Vec<String> {
    let mut rng = SplitMix64::new(0x2468_ACE0_1357_9BDF);
    let mut keys = Vec::with_capacity(n);
    let mut seen = BTreeSet::new();
    while keys.len() < n {
      let hi = rng.next_u64();
      let lo = rng.next_u64();
      let key = format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        (hi >> 16) as u16,
        (hi as u16) & 0x0FFF,
        (((lo >> 48) as u16) & 0x3FFF) | 0x8000,
        lo & 0xFFFF_FFFF_FFFF,
      );
      debug_assert_eq!(key.len(), 36);
      if seen.insert(key.clone()) {
        keys.push(key);
      }
    }
    keys
  }

  fn hash32_keys(n: usize) -> Vec<Vec<u8>> {
    let mut rng = SplitMix64::new(0x0F1E_2D3C_4B5A_6978);
    let mut keys = Vec::with_capacity(n);
    let mut seen = BTreeSet::new();
    while keys.len() < n {
      let mut key = Vec::with_capacity(32);
      for _ in 0..4 {
        key.extend_from_slice(&rng.next_u64().to_le_bytes());
      }
      debug_assert_eq!(key.len(), 32);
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

  fn build_segments(keys: &[Vec<String>]) -> Radix<String, u64> {
    let mut map = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(BorrowedKey::new(k.as_slice()), i as u64);
    }
    map
  }

  fn build_str(keys: &[String]) -> Radix<Utf8, u64> {
    let mut map = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(k.as_str(), i as u64);
    }
    map
  }

  fn build_str_box(keys: &[String]) -> Radix<Utf8, Box<u64>> {
    let mut map = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(k.as_str(), Box::new(i as u64));
    }
    map
  }

  fn build_radix_box(keys: &[Vec<u8>]) -> Radix<u8, Box<u64>> {
    let mut map = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(k.as_slice(), Box::new(i as u64));
    }
    map
  }

  fn build_arc(keys: &[Vec<u8>]) -> Radix<u8, Arc<u64>> {
    let mut map = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(k.as_slice(), Arc::new(i as u64));
    }
    map
  }

  fn build_ancestor_map(keys: &[Vec<u8>], prefixes: &[Vec<u8>]) -> Radix<u8, u64> {
    let mut map = build_radix(keys);
    map.insert(ROOT_PREFIX, ROOT_PREFIX_VALUE);
    for (m, prefix) in prefixes.iter().enumerate() {
      map.insert(prefix.as_slice(), 10_000 + m as u64);
    }
    map
  }

  fn build_prefix_marks(prefixes: &[Vec<u8>]) -> Radix<u8, u64> {
    let mut marks = Radix::new();
    for (m, prefix) in prefixes.iter().enumerate() {
      marks.insert(prefix.as_slice(), 10_000 + m as u64);
    }
    marks
  }

  fn build_sync_radix(keys: &[Vec<u8>]) -> SyncRadix<u8, u64> {
    let mut txn = SyncRadix::new().txn();
    for (i, k) in keys.iter().enumerate() {
      txn.insert(k.as_slice(), i as u64);
    }
    txn.commit()
  }

  fn bounded_range_pairs(keys: &[Vec<u8>]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut sorted = keys.to_vec();
    sorted.sort();
    let mut pairs = Vec::with_capacity(MODULE_COUNT - 1);
    for i in (0..sorted.len() - PATHS_PER_MODULE).step_by(PATHS_PER_MODULE) {
      pairs.push((sorted[i].clone(), sorted[i + PATHS_PER_MODULE].clone()));
    }
    pairs
  }

  struct Context {
    random_keys: Vec<Vec<u8>>,
    random_misses: Vec<Vec<u8>>,
    random_map: Radix<u8, u64>,
    path_keys: Vec<Vec<u8>>,
    path_misses: Vec<Vec<u8>>,
    path_prefixes: Vec<Vec<u8>>,
    path_map: Radix<u8, u64>,
    path_segments: Vec<Vec<String>>,
    segment_map: Radix<String, u64>,
    path_strings: Vec<String>,
    str_map: Radix<Utf8, u64>,
    arc_map: Radix<u8, Arc<u64>>,
    str_prefixes: Vec<String>,
    ancestor_map: Radix<u8, u64>,
    path_map_clone: Radix<u8, u64>,
    path_map_v2: Radix<u8, u64>,
    prefix_marks: Radix<u8, u64>,
    sync_path_map: SyncRadix<u8, u64>,
    path_range_pairs: Vec<(Vec<u8>, Vec<u8>)>,
    uuid_keys: Vec<String>,
    uuid_map: Radix<Utf8, u64>,
    uuid_box_map: RefCell<Radix<Utf8, Box<u64>>>,
    hash32_keys: Vec<Vec<u8>>,
    hash32_map: Radix<u8, u64>,
    hash32_box_map: RefCell<Radix<u8, Box<u64>>>,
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

      let path_strings: Vec<String> = path_keys
        .iter()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
      let str_prefixes: Vec<String> = path_prefixes
        .iter()
        .map(|p| String::from_utf8(p.clone()).unwrap())
        .collect();
      let path_segments: Vec<Vec<String>> = path_strings
        .iter()
        .map(|k| k.split('/').map(String::from).collect())
        .collect();
      let segment_map = build_segments(&path_segments);
      let str_map = build_str(&path_strings);
      let arc_map = build_arc(&path_keys);
      let ancestor_map = build_ancestor_map(&path_keys, &path_prefixes);
      let path_map_clone = path_map.clone();
      let mut path_map_v2 = path_map.clone();
      path_map_v2.insert(
        path_keys[CHANGED_MODULE * PATHS_PER_MODULE].as_slice(),
        999_999,
      );
      let prefix_marks = build_prefix_marks(&path_prefixes);
      let sync_path_map = build_sync_radix(&path_keys);
      let path_range_pairs = bounded_range_pairs(&path_keys);

      let uuid_keys = uuid_keys(KEY_COUNT);
      let uuid_map = build_str(&uuid_keys);
      let uuid_box_map = RefCell::new(build_str_box(&uuid_keys));

      let hash32_keys = hash32_keys(KEY_COUNT);
      let hash32_map = build_radix(&hash32_keys);
      let hash32_box_map = RefCell::new(build_radix_box(&hash32_keys));

      Self {
        random_keys,
        random_misses,
        random_map,
        path_keys,
        path_misses,
        path_prefixes,
        path_map,
        path_segments,
        segment_map,
        path_strings,
        str_map,
        arc_map,
        str_prefixes,
        ancestor_map,
        path_map_clone,
        path_map_v2,
        prefix_marks,
        sync_path_map,
        path_range_pairs,
        uuid_keys,
        uuid_map,
        uuid_box_map,
        hash32_keys,
        hash32_map,
        hash32_box_map,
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
  fn row_insert_segments(ctx: &Context) -> u64 {
    let map = build_segments(black_box(ctx.path_segments.as_slice()));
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
  fn row_get_hit_segments(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_segments.as_slice()) {
      let key = BorrowedKey::new(k.as_slice());
      sum = sum.wrapping_add(*black_box(ctx.segment_map.get(key)).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_get_hit_str(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_strings.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.str_map.get(k.as_str())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_get_hit_arc(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      sum = sum.wrapping_add(**black_box(ctx.arc_map.get(k.as_slice())).unwrap());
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

  /// Builds a trie of its own, which no snapshot shares, and empties it. What this has
  /// more than `insert/*` is the cost of the removals.
  fn insert_and_remove(keys: &[Vec<u8>]) -> u64 {
    let mut map: Radix<u8, u64> = Radix::new();
    for (i, k) in keys.iter().enumerate() {
      map.insert(k.as_slice(), i as u64);
    }
    let mut sum = 0u64;
    for k in keys {
      sum = sum.wrapping_add(black_box(map.remove(k.as_slice())).unwrap());
    }
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_remove_owned_random(ctx: &Context) -> u64 {
    insert_and_remove(black_box(ctx.random_keys.as_slice()))
  }

  #[inline(never)]
  fn row_remove_owned_paths(ctx: &Context) -> u64 {
    insert_and_remove(black_box(ctx.path_keys.as_slice()))
  }

  #[inline(never)]
  fn row_iter_random(ctx: &Context) -> u64 {
    black_box(black_box(&ctx.random_map).values().sum())
  }

  #[inline(never)]
  fn row_iter_paths(ctx: &Context) -> u64 {
    black_box(black_box(&ctx.path_map).values().sum())
  }

  #[inline(never)]
  fn row_iter_arc(ctx: &Context) -> u64 {
    black_box(black_box(&ctx.arc_map).values().map(|v| **v).sum())
  }

  /// The first ten entries from every eighth key on.
  fn range_10(map: &Radix<u8, u64>, keys: &[Vec<u8>]) -> u64 {
    let mut sum = 0u64;
    for from in keys.iter().step_by(8) {
      for (k, v) in map.seek_lower_bound(from.as_slice()).take(10) {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_range_10_random(ctx: &Context) -> u64 {
    range_10(&ctx.random_map, black_box(ctx.random_keys.as_slice()))
  }

  #[inline(never)]
  fn row_range_10_paths(ctx: &Context) -> u64 {
    range_10(&ctx.path_map, black_box(ctx.path_keys.as_slice()))
  }

  /// [`range_10`] with lent keys, in the same memory for all ranges.
  fn scan_10(map: &Radix<u8, u64>, keys: &[Vec<u8>]) -> u64 {
    let mut scratch = Scratch::new();
    let mut sum = 0u64;
    for from in keys.iter().step_by(8) {
      let mut scan = map.scan::<Vec<u8>, _, _>(from.., &mut scratch).unwrap();
      for _ in 0..10 {
        let Some((k, v)) = scan.try_next().unwrap() else {
          break;
        };
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_scan_10_random(ctx: &Context) -> u64 {
    scan_10(&ctx.random_map, black_box(ctx.random_keys.as_slice()))
  }

  #[inline(never)]
  fn row_scan_10_paths(ctx: &Context) -> u64 {
    scan_10(&ctx.path_map, black_box(ctx.path_keys.as_slice()))
  }

  #[inline(never)]
  fn row_prefix_walk_lent_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      let mut walk = ctx.path_map.walk_prefix(prefix.as_slice());
      while let Some((k, v)) = walk.next_ref() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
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

  #[inline(never)]
  fn row_snapshot_insert_segments(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SNAPSHOT_INNER {
      let mut snap = black_box(&ctx.segment_map).clone();
      let key = BorrowedKey::new(black_box(SNAPSHOT_PROBE_SEGMENTS));
      let _ = black_box(snap.insert(key, black_box(42u64)));
      sum = sum.wrapping_add(snap.len() as u64);
      black_box(snap);
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_insert_str(ctx: &Context) -> u64 {
    let map = build_str(black_box(ctx.path_strings.as_slice()));
    let len = map.len() as u64;
    black_box(map);
    len
  }

  #[inline(never)]
  fn row_walk_prefix_str(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.str_prefixes.as_slice()) {
      let mut walk = ctx.str_map.walk_prefix(prefix.as_str());
      while let Some((k, v)) = walk.next_ref() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_get_ancestor_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.ancestor_map.get_ancestor(k.as_slice())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_strict_ancestor_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.ancestor_map.strict_ancestor(k.as_slice())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_ancestors_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      for v in ctx.ancestor_map.ancestors(k.as_slice()) {
        sum = sum.wrapping_add(*black_box(v));
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_walk_path_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      for (ak, v) in ctx.ancestor_map.walk_path(k.as_slice()) {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(ak.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_walk_path_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      for (ak, v) in ctx.ancestor_map.walk_path(k.as_slice()).rev() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(ak.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_minimum_maximum_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SMALL_INNER {
      let (min_k, min_v) = black_box(ctx.path_map.minimum()).unwrap();
      let (max_k, max_v) = black_box(ctx.path_map.maximum()).unwrap();
      sum = sum
        .wrapping_add(*min_v)
        .wrapping_add(min_k.len() as u64)
        .wrapping_add(*max_v)
        .wrapping_add(max_k.len() as u64);
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_first_last_value_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SMALL_INNER {
      let first = *black_box(ctx.path_map.first_value()).unwrap();
      let last = *black_box(ctx.path_map.last_value()).unwrap();
      sum = sum.wrapping_add(first).wrapping_add(last);
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_iter_entries_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for (k, v) in black_box(&ctx.path_map).iter() {
      sum = sum
        .wrapping_add(*black_box(v))
        .wrapping_add(black_box(k.len()) as u64);
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_values_rev_paths(ctx: &Context) -> u64 {
    black_box(black_box(&ctx.path_map).values().rev().sum())
  }

  #[inline(never)]
  fn row_values_range_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for (lo, hi) in black_box(ctx.path_range_pairs.as_slice()) {
      for v in ctx.path_map.values_range::<[u8], _>((
        Bound::Included(lo.as_slice()),
        Bound::Excluded(hi.as_slice()),
      )) {
        sum = sum.wrapping_add(*black_box(v));
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_descendants_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for v in ctx.ancestor_map.descendants(prefix.as_slice()) {
        sum = sum.wrapping_add(*black_box(v));
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_descendants_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for v in ctx.ancestor_map.descendants(prefix.as_slice()).rev() {
        sum = sum.wrapping_add(*black_box(v));
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_range_10_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for from in black_box(ctx.path_keys.as_slice()).iter().step_by(8) {
      for (k, v) in ctx
        .path_map
        .range::<[u8], _>((Bound::Unbounded, Bound::Included(from.as_slice())))
        .rev()
        .take(10)
      {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_scan_10_rev_paths(ctx: &Context) -> u64 {
    let mut scratch = Scratch::new();
    let mut sum = 0u64;
    for from in black_box(ctx.path_keys.as_slice()).iter().step_by(8) {
      let mut scan = ctx
        .path_map
        .scan::<[u8], _, _>(
          (Bound::Unbounded, Bound::Included(from.as_slice())),
          &mut scratch,
        )
        .unwrap();
      for _ in 0..10 {
        let Some((k, v)) = scan.try_next_back().unwrap() else {
          break;
        };
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_scan_prefix_paths(ctx: &Context) -> u64 {
    let mut scratch = Scratch::new();
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      let mut scan = ctx
        .path_map
        .scan_prefix(prefix.as_slice(), &mut scratch)
        .unwrap();
      while let Some((k, v)) = scan.try_next().unwrap() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_range_bounded_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for (lo, hi) in black_box(ctx.path_range_pairs.as_slice()) {
      for (k, v) in ctx.path_map.range::<[u8], _>((
        Bound::Included(lo.as_slice()),
        Bound::Excluded(hi.as_slice()),
      )) {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_range_bounded_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for (lo, hi) in black_box(ctx.path_range_pairs.as_slice()) {
      for (k, v) in ctx
        .path_map
        .range::<[u8], _>((
          Bound::Included(lo.as_slice()),
          Bound::Excluded(hi.as_slice()),
        ))
        .rev()
      {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_prefix_walk_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for (k, v) in ctx.path_map.walk_prefix(prefix.as_slice()).rev() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_prefix_walk_lent_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      let mut walk = ctx.path_map.walk_prefix(prefix.as_slice());
      while let Some((k, v)) = walk.next_back_ref() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_prefix_walk_strict_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for (k, v) in ctx.ancestor_map.walk_prefix_strict(prefix.as_slice()) {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_prefix_walk_strict_rev_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for (k, v) in ctx.ancestor_map.walk_prefix_strict(prefix.as_slice()).rev() {
        sum = sum
          .wrapping_add(*black_box(v))
          .wrapping_add(black_box(k.len()) as u64);
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_versions_ptr_eq(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SMALL_INNER {
      if black_box(ctx.path_map.ptr_eq(black_box(&ctx.path_map_clone))) {
        sum += 1;
      }
      if !black_box(ctx.path_map.ptr_eq(black_box(&ctx.path_map_v2))) {
        sum += 2;
      }
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_versions_shares_prefix(ctx: &Context) -> u64 {
    let mut shared = 0u64;
    for _ in 0..SMALL_INNER {
      for prefix in black_box(ctx.path_prefixes.as_slice()) {
        if black_box(
          ctx
            .path_map_v2
            .shares_prefix(black_box(&ctx.path_map), prefix.as_slice()),
        ) {
          shared += 1;
        }
      }
    }
    black_box(shared)
  }

  #[inline(never)]
  fn row_versions_for_each_changed(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SMALL_INNER {
      ctx.path_map_v2.for_each_changed(
        black_box(&ctx.path_map),
        black_box(&ctx.prefix_marks),
        |m| {
          sum = sum.wrapping_add(*black_box(m));
        },
      );
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_delete_exact_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.path_map).clone();
    let mut deleted = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      if black_box(map.delete_exact(k.as_slice())) {
        deleted += 1;
      }
    }
    black_box(map);
    black_box(deleted)
  }

  #[inline(never)]
  fn row_upsert_with_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.path_map).clone();
    for k in black_box(ctx.path_keys.as_slice()) {
      map.upsert_with(k.as_slice(), |old| old.map(|v| v + 1));
    }
    map.upsert_with(black_box(SNAPSHOT_PROBE_KEY), |_| Some(99u64));
    map.upsert_with(black_box(SNAPSHOT_PROBE_KEY), |_| None);
    let sum: u64 = map.values().sum();
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_remove_descendants_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.ancestor_map).clone();
    let mut removed = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      removed += black_box(map.remove_descendants(prefix.as_slice())) as u64;
    }
    black_box(map);
    black_box(removed)
  }

  #[inline(never)]
  fn row_drain_descendants_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.ancestor_map).clone();
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for v in black_box(map.drain_descendants(prefix.as_slice())) {
        sum = sum.wrapping_add(v);
      }
    }
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_delete_prefix_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.ancestor_map).clone();
    let mut removed = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      removed += black_box(map.delete_prefix(prefix.as_slice())) as u64;
    }
    black_box(map);
    black_box(removed)
  }

  #[inline(never)]
  fn row_drain_prefix_paths(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.ancestor_map).clone();
    let mut sum = 0u64;
    for prefix in black_box(ctx.path_prefixes.as_slice()) {
      for v in black_box(map.drain_prefix(prefix.as_slice())) {
        sum = sum.wrapping_add(v);
      }
    }
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_sync_get_hit_paths(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.sync_path_map.get(k.as_slice())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_sync_txn_insert_commit(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for _ in 0..SNAPSHOT_INNER {
      let mut txn = black_box(&ctx.sync_path_map).txn();
      let _ = black_box(txn.insert(black_box(SNAPSHOT_PROBE_KEY), black_box(42u64)));
      let committed = txn.commit();
      sum = sum.wrapping_add(committed.len() as u64);
      black_box(committed);
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_sync_txn_remove_commit(ctx: &Context) -> u64 {
    let mut txn = black_box(&ctx.sync_path_map).txn();
    let mut sum = 0u64;
    for k in black_box(ctx.path_keys.as_slice()) {
      sum = sum.wrapping_add(black_box(txn.remove(k.as_slice())).unwrap());
    }
    let committed = txn.commit();
    sum = sum.wrapping_add(committed.len() as u64);
    black_box(committed);
    black_box(sum)
  }

  #[inline(never)]
  fn row_insert_uuid(ctx: &Context) -> u64 {
    let map = build_str(black_box(ctx.uuid_keys.as_slice()));
    let len = map.len() as u64;
    black_box(map);
    len
  }

  #[inline(never)]
  fn row_insert_hash32(ctx: &Context) -> u64 {
    let map = build_radix(black_box(ctx.hash32_keys.as_slice()));
    let len = map.len() as u64;
    black_box(map);
    len
  }

  #[inline(never)]
  fn row_get_hit_uuid(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.uuid_keys.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.uuid_map.get(k.as_str())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_get_hit_hash32(ctx: &Context) -> u64 {
    let mut sum = 0u64;
    for k in black_box(ctx.hash32_keys.as_slice()) {
      sum = sum.wrapping_add(*black_box(ctx.hash32_map.get(k.as_slice())).unwrap());
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_remove_uuid(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.uuid_map).clone();
    let mut sum = 0u64;
    for k in black_box(ctx.uuid_keys.as_slice()) {
      sum = sum.wrapping_add(black_box(map.remove(k.as_str())).unwrap());
    }
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_remove_hash32(ctx: &Context) -> u64 {
    let mut map = black_box(&ctx.hash32_map).clone();
    let mut sum = 0u64;
    for k in black_box(ctx.hash32_keys.as_slice()) {
      sum = sum.wrapping_add(black_box(map.remove(k.as_slice())).unwrap());
    }
    black_box(map);
    black_box(sum)
  }

  #[inline(never)]
  fn row_update_in_place_uuid(ctx: &Context) -> u64 {
    let mut map = ctx.uuid_box_map.borrow_mut();
    let mut sum = 0u64;
    for k in black_box(ctx.uuid_keys.as_slice()) {
      map.upsert_with(k.as_str(), |old| {
        let mut v = old.unwrap();
        let n = *v;
        sum = sum.wrapping_add(n);
        *v = black_box(n);
        Some(v)
      });
    }
    black_box(sum)
  }

  #[inline(never)]
  fn row_update_in_place_hash32(ctx: &Context) -> u64 {
    let mut map = ctx.hash32_box_map.borrow_mut();
    let mut sum = 0u64;
    for k in black_box(ctx.hash32_keys.as_slice()) {
      map.upsert_with(k.as_slice(), |old| {
        let mut v = old.unwrap();
        let n = *v;
        sum = sum.wrapping_add(n);
        *v = black_box(n);
        Some(v)
      });
    }
    black_box(sum)
  }

  struct Case {
    name: &'static str,
    expect_zero_alloc: bool,
    func: fn(&Context) -> u64,
  }

  const CASES: &[Case] = &[
    Case {
      name: "insert/random",
      expect_zero_alloc: false,
      func: row_insert_random,
    },
    Case {
      name: "insert/paths",
      expect_zero_alloc: false,
      func: row_insert_paths,
    },
    Case {
      name: "insert/segments",
      expect_zero_alloc: false,
      func: row_insert_segments,
    },
    Case {
      name: "get_hit/random",
      expect_zero_alloc: true,
      func: row_get_hit_random,
    },
    Case {
      name: "get_hit/paths",
      expect_zero_alloc: true,
      func: row_get_hit_paths,
    },
    Case {
      name: "get_hit/segments",
      expect_zero_alloc: true,
      func: row_get_hit_segments,
    },
    Case {
      name: "get_hit/str",
      expect_zero_alloc: true,
      func: row_get_hit_str,
    },
    Case {
      name: "get_hit/arc",
      expect_zero_alloc: true,
      func: row_get_hit_arc,
    },
    Case {
      name: "get_miss/random",
      expect_zero_alloc: true,
      func: row_get_miss_random,
    },
    Case {
      name: "get_miss/paths",
      expect_zero_alloc: true,
      func: row_get_miss_paths,
    },
    Case {
      name: "remove/random",
      expect_zero_alloc: false,
      func: row_remove_random,
    },
    Case {
      name: "remove/paths",
      expect_zero_alloc: false,
      func: row_remove_paths,
    },
    Case {
      name: "remove_owned/random",
      expect_zero_alloc: false,
      func: row_remove_owned_random,
    },
    Case {
      name: "remove_owned/paths",
      expect_zero_alloc: false,
      func: row_remove_owned_paths,
    },
    Case {
      name: "iter/random",
      expect_zero_alloc: false,
      func: row_iter_random,
    },
    Case {
      name: "iter/paths",
      expect_zero_alloc: false,
      func: row_iter_paths,
    },
    Case {
      name: "iter/arc",
      expect_zero_alloc: false,
      func: row_iter_arc,
    },
    Case {
      name: "range_10/random",
      expect_zero_alloc: false,
      func: row_range_10_random,
    },
    Case {
      name: "range_10/paths",
      expect_zero_alloc: false,
      func: row_range_10_paths,
    },
    Case {
      name: "scan_10/random",
      expect_zero_alloc: false,
      func: row_scan_10_random,
    },
    Case {
      name: "scan_10/paths",
      expect_zero_alloc: false,
      func: row_scan_10_paths,
    },
    Case {
      name: "prefix_walk_lent/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_lent_paths,
    },
    Case {
      name: "prefix_walk/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_paths,
    },
    Case {
      name: "prefix_descendants/paths",
      expect_zero_alloc: false,
      func: row_prefix_descendants_paths,
    },
    Case {
      name: "snapshot_insert/paths",
      expect_zero_alloc: false,
      func: row_snapshot_insert_paths,
    },
    Case {
      name: "snapshot_insert/segments",
      expect_zero_alloc: false,
      func: row_snapshot_insert_segments,
    },
    Case {
      name: "insert/str",
      expect_zero_alloc: false,
      func: row_insert_str,
    },
    Case {
      name: "walk_prefix/str",
      expect_zero_alloc: false,
      func: row_walk_prefix_str,
    },
    Case {
      name: "get_ancestor/paths",
      expect_zero_alloc: true,
      func: row_get_ancestor_paths,
    },
    Case {
      name: "strict_ancestor/paths",
      expect_zero_alloc: true,
      func: row_strict_ancestor_paths,
    },
    Case {
      name: "ancestors/paths",
      expect_zero_alloc: false,
      func: row_ancestors_paths,
    },
    Case {
      name: "walk_path/paths",
      expect_zero_alloc: false,
      func: row_walk_path_paths,
    },
    Case {
      name: "walk_path_rev/paths",
      expect_zero_alloc: false,
      func: row_walk_path_rev_paths,
    },
    Case {
      name: "minimum_maximum/paths",
      expect_zero_alloc: false,
      func: row_minimum_maximum_paths,
    },
    Case {
      name: "first_last_value/paths",
      expect_zero_alloc: true,
      func: row_first_last_value_paths,
    },
    Case {
      name: "iter_entries/paths",
      expect_zero_alloc: false,
      func: row_iter_entries_paths,
    },
    Case {
      name: "values_rev/paths",
      expect_zero_alloc: false,
      func: row_values_rev_paths,
    },
    Case {
      name: "values_range/paths",
      expect_zero_alloc: false,
      func: row_values_range_paths,
    },
    Case {
      name: "descendants/paths",
      expect_zero_alloc: false,
      func: row_descendants_paths,
    },
    Case {
      name: "descendants_rev/paths",
      expect_zero_alloc: false,
      func: row_descendants_rev_paths,
    },
    Case {
      name: "range_10_rev/paths",
      expect_zero_alloc: false,
      func: row_range_10_rev_paths,
    },
    Case {
      name: "scan_10_rev/paths",
      expect_zero_alloc: false,
      func: row_scan_10_rev_paths,
    },
    Case {
      name: "scan_prefix/paths",
      expect_zero_alloc: false,
      func: row_scan_prefix_paths,
    },
    Case {
      name: "range_bounded/paths",
      expect_zero_alloc: false,
      func: row_range_bounded_paths,
    },
    Case {
      name: "range_bounded_rev/paths",
      expect_zero_alloc: false,
      func: row_range_bounded_rev_paths,
    },
    Case {
      name: "prefix_walk_rev/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_rev_paths,
    },
    Case {
      name: "prefix_walk_lent_rev/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_lent_rev_paths,
    },
    Case {
      name: "prefix_walk_strict/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_strict_paths,
    },
    Case {
      name: "prefix_walk_strict_rev/paths",
      expect_zero_alloc: false,
      func: row_prefix_walk_strict_rev_paths,
    },
    Case {
      name: "versions/ptr_eq",
      expect_zero_alloc: true,
      func: row_versions_ptr_eq,
    },
    Case {
      name: "versions/shares_prefix",
      expect_zero_alloc: true,
      func: row_versions_shares_prefix,
    },
    Case {
      name: "versions/for_each_changed",
      expect_zero_alloc: false,
      func: row_versions_for_each_changed,
    },
    Case {
      name: "delete_exact/paths",
      expect_zero_alloc: false,
      func: row_delete_exact_paths,
    },
    Case {
      name: "upsert_with/paths",
      expect_zero_alloc: false,
      func: row_upsert_with_paths,
    },
    Case {
      name: "remove_descendants/paths",
      expect_zero_alloc: false,
      func: row_remove_descendants_paths,
    },
    Case {
      name: "drain_descendants/paths",
      expect_zero_alloc: false,
      func: row_drain_descendants_paths,
    },
    Case {
      name: "delete_prefix/paths",
      expect_zero_alloc: false,
      func: row_delete_prefix_paths,
    },
    Case {
      name: "drain_prefix/paths",
      expect_zero_alloc: false,
      func: row_drain_prefix_paths,
    },
    Case {
      name: "sync/get_hit_paths",
      expect_zero_alloc: true,
      func: row_sync_get_hit_paths,
    },
    Case {
      name: "sync/txn_insert_commit",
      expect_zero_alloc: false,
      func: row_sync_txn_insert_commit,
    },
    Case {
      name: "sync/txn_remove_commit",
      expect_zero_alloc: false,
      func: row_sync_txn_remove_commit,
    },
    Case {
      name: "insert/uuid",
      expect_zero_alloc: false,
      func: row_insert_uuid,
    },
    Case {
      name: "insert/hash32",
      expect_zero_alloc: false,
      func: row_insert_hash32,
    },
    Case {
      name: "get_hit/uuid",
      expect_zero_alloc: true,
      func: row_get_hit_uuid,
    },
    Case {
      name: "get_hit/hash32",
      expect_zero_alloc: true,
      func: row_get_hit_hash32,
    },
    Case {
      name: "remove/uuid",
      expect_zero_alloc: false,
      func: row_remove_uuid,
    },
    Case {
      name: "remove/hash32",
      expect_zero_alloc: false,
      func: row_remove_hash32,
    },
    Case {
      name: "update_in_place/uuid",
      expect_zero_alloc: true,
      func: row_update_in_place_uuid,
    },
    Case {
      name: "update_in_place/hash32",
      expect_zero_alloc: true,
      func: row_update_in_place_hash32,
    },
  ];

  fn find_case(name: &str) -> &'static Case {
    CASES.iter().find(|c| c.name == name).unwrap_or_else(|| {
      eprintln!("unknown icount case: `{name}`");
      process::exit(2);
    })
  }

  /// What `range_10` has to add up to, from a sorted list.
  fn ten_from_every_eighth(keys: &[Vec<u8>]) -> u64 {
    let mut sorted: Vec<_> = keys.iter().zip(0u64..).collect();
    sorted.sort();
    let mut sum = 0;
    for from in keys.iter().step_by(8) {
      let at = sorted.partition_point(|(key, _)| *key < from);
      let ten = sorted[at..].iter().take(10);
      sum += ten.map(|(key, i)| key.len() as u64 + i).sum::<u64>();
    }
    sum
  }

  /// What `range_10_rev` and `scan_10_rev` have to add up to, from a sorted list.
  fn ten_rev_from_every_eighth(keys: &[Vec<u8>]) -> u64 {
    let mut sorted: Vec<_> = keys.iter().zip(0u64..).collect();
    sorted.sort();
    let mut sum = 0;
    for from in keys.iter().step_by(8) {
      let end = sorted.partition_point(|(key, _)| *key <= from);
      let ten = sorted[..end].iter().rev().take(10);
      sum += ten.map(|(key, i)| key.len() as u64 + i).sum::<u64>();
    }
    sum
  }

  fn bounded_range_expected(keys: &[Vec<u8>], pairs: &[(Vec<u8>, Vec<u8>)], with_len: bool) -> u64 {
    let mut sorted: Vec<_> = keys.iter().zip(0u64..).collect();
    sorted.sort();
    let mut sum = 0u64;
    for (lo, hi) in pairs {
      for (k, i) in &sorted {
        if *k >= lo && *k < hi {
          sum = sum.wrapping_add(*i);
          if with_len {
            sum = sum.wrapping_add(k.len() as u64);
          }
        }
      }
    }
    sum
  }

  fn minmax_expected(keys: &[Vec<u8>], with_len: bool) -> u64 {
    let mut sorted: Vec<_> = keys.iter().zip(0u64..).collect();
    sorted.sort();
    let (min_k, min_v) = sorted.first().unwrap();
    let (max_k, max_v) = sorted.last().unwrap();
    let mut one = min_v.wrapping_add(*max_v);
    if with_len {
      one = one
        .wrapping_add(min_k.len() as u64)
        .wrapping_add(max_k.len() as u64);
    }
    one.wrapping_mul(SMALL_INNER as u64)
  }

  fn expected_checksum(ctx: &Context, name: &str) -> u64 {
    let value_sum = ((KEY_COUNT - 1) * KEY_COUNT / 2) as u64;
    let path_len_sum: u64 = ctx.path_keys.iter().map(|k| k.len() as u64).sum();
    let prefix_value_sum: u64 = (0..MODULE_COUNT).map(|m| 10_000 + m as u64).sum();
    let prefix_len_sum: u64 = ctx.path_prefixes.iter().map(|p| p.len() as u64).sum();
    let ancestors_sum = (KEY_COUNT as u64)
      .wrapping_mul(ROOT_PREFIX_VALUE)
      .wrapping_add((PATHS_PER_MODULE as u64).wrapping_mul(prefix_value_sum))
      .wrapping_add(value_sum);
    let walk_path_sum = ancestors_sum
      .wrapping_add((KEY_COUNT as u64).wrapping_mul(ROOT_PREFIX.len() as u64))
      .wrapping_add((PATHS_PER_MODULE as u64).wrapping_mul(prefix_len_sum))
      .wrapping_add(path_len_sum);
    match name {
      "insert/random" | "insert/paths" | "insert/segments" | "insert/str" | "insert/uuid"
      | "insert/hash32" => KEY_COUNT as u64,
      "get_hit/random"
      | "get_hit/paths"
      | "get_hit/segments"
      | "get_hit/str"
      | "get_hit/arc"
      | "get_hit/uuid"
      | "get_hit/hash32"
      | "iter/random"
      | "iter/paths"
      | "iter/arc"
      | "remove/random"
      | "remove/paths"
      | "remove/uuid"
      | "remove/hash32"
      | "remove_owned/random"
      | "remove_owned/paths"
      | "update_in_place/uuid"
      | "update_in_place/hash32"
      | "get_ancestor/paths"
      | "values_rev/paths"
      | "descendants/paths"
      | "descendants_rev/paths"
      | "drain_descendants/paths"
      | "sync/get_hit_paths"
      | "sync/txn_remove_commit" => value_sum,
      "get_miss/random" | "get_miss/paths" => 0,
      "range_10/random" | "scan_10/random" => ten_from_every_eighth(&ctx.random_keys),
      "range_10/paths" | "scan_10/paths" => ten_from_every_eighth(&ctx.path_keys),
      "range_10_rev/paths" | "scan_10_rev/paths" => ten_rev_from_every_eighth(&ctx.path_keys),
      "values_range/paths" => bounded_range_expected(&ctx.path_keys, &ctx.path_range_pairs, false),
      "range_bounded/paths" | "range_bounded_rev/paths" => {
        bounded_range_expected(&ctx.path_keys, &ctx.path_range_pairs, true)
      }
      "prefix_walk/paths"
      | "prefix_walk_lent/paths"
      | "prefix_walk_rev/paths"
      | "prefix_walk_lent_rev/paths"
      | "prefix_walk_strict/paths"
      | "prefix_walk_strict_rev/paths"
      | "scan_prefix/paths"
      | "walk_prefix/str"
      | "iter_entries/paths" => value_sum.wrapping_add(path_len_sum),
      "prefix_descendants/paths" => value_sum,
      "snapshot_insert/paths" | "snapshot_insert/segments" | "sync/txn_insert_commit" => {
        (SNAPSHOT_INNER * (KEY_COUNT + 1)) as u64
      }
      "strict_ancestor/paths" => (PATHS_PER_MODULE as u64).wrapping_mul(prefix_value_sum),
      "ancestors/paths" => ancestors_sum,
      "walk_path/paths" | "walk_path_rev/paths" => walk_path_sum,
      "minimum_maximum/paths" => minmax_expected(&ctx.path_keys, true),
      "first_last_value/paths" => minmax_expected(&ctx.path_keys, false),
      "versions/ptr_eq" => (SMALL_INNER * 3) as u64,
      "versions/shares_prefix" => (SMALL_INNER * (MODULE_COUNT - 1)) as u64,
      "versions/for_each_changed" => {
        (SMALL_INNER as u64).wrapping_mul(10_000 + CHANGED_MODULE as u64)
      }
      "delete_exact/paths" | "remove_descendants/paths" => KEY_COUNT as u64,
      "upsert_with/paths" => value_sum.wrapping_add(KEY_COUNT as u64),
      "delete_prefix/paths" => (KEY_COUNT + MODULE_COUNT) as u64,
      "drain_prefix/paths" => value_sum.wrapping_add(prefix_value_sum),
      other => panic!("missing expected checksum for case `{other}`"),
    }
  }

  fn check_cases(ctx: &Context) {
    for case in CASES {
      let got = (case.func)(ctx);
      let want = expected_checksum(ctx, case.name);
      if got != want {
        eprintln!(
          "icount check failed for `{}`: got {got}, expected {want}",
          case.name
        );
        process::exit(1);
      }
    }
    println!("icount check ok ({} cases)", CASES.len());
  }

  fn check_alloc_cases(ctx: &Context) {
    // Prime thread-local storage once before opening any measurement window.
    let _ = measure_alloc(|| 0);
    let mut observed_alloc = false;

    for case in CASES {
      for _ in 0..WARMUP_ITERS {
        black_box((case.func)(black_box(ctx)));
      }
      let want = expected_checksum(ctx, case.name);
      let (sum1, stats1) = measure_alloc(|| (case.func)(black_box(ctx)));
      let (sum2, stats2) = measure_alloc(|| (case.func)(black_box(ctx)));
      if sum1 != want || sum2 != want {
        eprintln!(
          "icount alloc check failed for `{}`: checksum ({sum1}, {sum2}) != {want}",
          case.name
        );
        process::exit(1);
      }
      if stats1 != stats2 {
        eprintln!(
          "icount alloc check failed for `{}`: non-deterministic allocations ({stats1:?} vs {stats2:?})",
          case.name
        );
        process::exit(1);
      }
      if stats1.peak_bytes > stats1.alloc_bytes {
        eprintln!(
          "icount alloc check failed for `{}`: peak_bytes ({}) > alloc_bytes ({})",
          case.name, stats1.peak_bytes, stats1.alloc_bytes
        );
        process::exit(1);
      }
      if case.expect_zero_alloc
        && (stats1.alloc_count != 0 || stats1.alloc_bytes != 0 || stats1.peak_bytes != 0)
      {
        eprintln!(
          "icount alloc check failed for `{}`: expected 0 allocations, got {stats1:?}",
          case.name
        );
        process::exit(1);
      }
      if stats1.alloc_count > 0 {
        observed_alloc = true;
      }
    }
    if !observed_alloc {
      eprintln!("icount alloc check failed: no benchmark case recorded any heap allocation");
      process::exit(1);
    }
    println!("icount alloc check ok ({} cases)", CASES.len());
  }

  fn emit_alloc_json(ctx: &Context, selected: Option<&str>) {
    let _ = measure_alloc(|| 0);

    let targets: Vec<&'static Case> = match selected {
      Some(name) => vec![find_case(name)],
      None => CASES.iter().collect(),
    };

    println!("{{");
    println!("  \"cases\": {{");
    for (idx, case) in targets.iter().enumerate() {
      for _ in 0..WARMUP_ITERS {
        black_box((case.func)(black_box(ctx)));
      }
      let (_, stats) = measure_alloc(|| (case.func)(black_box(ctx)));
      let comma = if idx + 1 < targets.len() { "," } else { "" };
      println!(
        "    \"{}\": {{\"alloc_count\": {}, \"alloc_bytes\": {}, \"peak_bytes\": {}}}{comma}",
        case.name, stats.alloc_count, stats.alloc_bytes, stats.peak_bytes
      );
    }
    println!("  }}");
    println!("}}");
  }

  fn run_counted(ctx: &Context, name: &str, iters: usize) {
    let case = find_case(name);
    for _ in 0..WARMUP_ITERS {
      black_box((case.func)(black_box(ctx)));
    }
    let mut checksum = 0u64;
    for _ in 0..iters {
      checksum = checksum.wrapping_add(black_box((case.func)(black_box(ctx))));
    }
    black_box(checksum);
    // Fixed-width formatting keeps stdout length identical across k1 and k2 runs.
    println!("{name} {iters:08} {checksum:016x}");
  }

  fn usage() -> ! {
    eprintln!(
      "usage: icount --list | --check | --alloc [--check | <case>] | <case> <iters> | --only <case> --iterations <iters>"
    );
    process::exit(2);
  }

  pub(super) fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
      let ctx = Context::new();
      check_cases(&ctx);
      return;
    }

    let mut list = false;
    let mut check = false;
    let mut alloc = false;
    let mut only: Option<String> = None;
    let mut iterations: Option<usize> = None;
    let mut positional: Vec<String> = Vec::new();

    let mut idx = 0;
    while idx < args.len() {
      match args[idx].as_str() {
        "--list" => {
          list = true;
          idx += 1;
        }
        "--check" | "--test" => {
          check = true;
          idx += 1;
        }
        "--alloc" => {
          alloc = true;
          idx += 1;
        }
        "--only" => {
          idx += 1;
          if idx >= args.len() {
            usage();
          }
          only = Some(args[idx].clone());
          idx += 1;
        }
        "--iterations" => {
          idx += 1;
          if idx >= args.len() {
            usage();
          }
          iterations = Some(args[idx].parse::<usize>().unwrap_or_else(|_| usage()));
          idx += 1;
        }
        "--bench" => {
          idx += 1;
        }
        flag if flag.starts_with('-') => usage(),
        value => {
          positional.push(value.to_owned());
          idx += 1;
        }
      }
    }

    if list {
      if check || alloc || only.is_some() || iterations.is_some() || !positional.is_empty() {
        usage();
      }
      for case in CASES {
        println!("{}", case.name);
      }
      return;
    }

    let ctx = Context::new();

    if alloc {
      if iterations.is_some() {
        usage();
      }
      if check {
        if only.is_some() || !positional.is_empty() {
          usage();
        }
        check_alloc_cases(&ctx);
        return;
      }
      let selected = match (only.as_deref(), positional.as_slice()) {
        (Some(name), []) => Some(name),
        (None, [name]) => Some(name.as_str()),
        (None, []) => None,
        _ => usage(),
      };
      emit_alloc_json(&ctx, selected);
      return;
    }

    if check {
      if only.is_some() || iterations.is_some() || !positional.is_empty() {
        usage();
      }
      check_cases(&ctx);
      return;
    }

    if only.is_none() && iterations.is_none() && positional.is_empty() {
      check_cases(&ctx);
      return;
    }

    let (case_name, iters) = match (only, iterations, positional.as_slice()) {
      (Some(name), Some(n), []) => (name, n),
      (None, None, [name, n_str]) => {
        let n = n_str.parse::<usize>().unwrap_or_else(|_| usage());
        (name.clone(), n)
      }
      _ => usage(),
    };

    if iters == 0 {
      eprintln!("iterations must be positive");
      process::exit(2);
    }

    run_counted(&ctx, &case_name, iters);
  }
}

#[cfg(not(miri))]
fn main() {
  driver::main();
}

#[cfg(miri)]
fn main() {}
