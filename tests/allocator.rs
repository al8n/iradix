use core::{
  alloc::{AllocError, Allocator, GlobalAlloc, Layout},
  cell::Cell,
  cmp::Ordering,
  marker::PhantomData,
  ops::Bound::{Excluded, Included, Unbounded},
  ptr::NonNull,
  sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};
use std::{
  alloc::{Global, System},
  borrow::Cow,
  panic::{AssertUnwindSafe, catch_unwind},
  rc::Rc,
  sync::Arc,
};

use iradix::{BorrowedKey, Scratch, SharedAllocator, Utf8, sync, unsync};

thread_local! {
  static TRACK_DEPTH: Cell<usize> = const { Cell::new(0) };
  static GLOBAL_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

#[global_allocator]
static GLOBAL: TrackingGlobal = TrackingGlobal;

struct TrackingGlobal;

fn record_global_alloc() {
  if TRACK_DEPTH.try_with(Cell::get).unwrap_or(0) != 0 {
    let _ = GLOBAL_ALLOCS.try_with(|calls| calls.set(calls.get().wrapping_add(1)));
  }
}

// SAFETY: All requests go unmodified to System. The counters use only
// const-initialized, destructor-free thread locals and never allocate.
unsafe impl GlobalAlloc for TrackingGlobal {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    record_global_alloc();
    // SAFETY: The caller supplied a valid nonzero layout.
    unsafe { System.alloc(layout) }
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    record_global_alloc();
    // SAFETY: The caller supplied a valid nonzero layout.
    unsafe { System.alloc_zeroed(layout) }
  }

  unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    record_global_alloc();
    // SAFETY: The pointer belongs to System and the caller guarantees size fits.
    unsafe { System.realloc(ptr, layout, size) }
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    // SAFETY: All global allocations originate from System.
    unsafe { System.dealloc(ptr, layout) }
  }
}

fn assert_zero_global_allocs(run: impl FnOnce()) {
  struct Scope;
  impl Drop for Scope {
    fn drop(&mut self) {
      TRACK_DEPTH.set(TRACK_DEPTH.get() - 1);
    }
  }

  if TRACK_DEPTH.get() == 0 {
    GLOBAL_ALLOCS.set(0);
  }
  TRACK_DEPTH.set(TRACK_DEPTH.get() + 1);
  let guard = Scope;
  run();
  drop(guard);
  assert_eq!(GLOBAL_ALLOCS.get(), 0);
}

#[derive(Default)]
struct Counts {
  alloc_calls: AtomicUsize,
  dealloc_calls: AtomicUsize,
  live_allocs: AtomicUsize,
  live_bytes: AtomicUsize,
}

#[derive(Clone, Default)]
struct CountingAlloc {
  counts: Arc<Counts>,
  _state: [u64; 8],
}

impl CountingAlloc {
  fn assert_empty(&self) {
    let allocated = self.counts.alloc_calls.load(Relaxed);
    assert!(allocated > 0);
    assert_eq!(self.counts.dealloc_calls.load(Relaxed), allocated);
    assert_eq!(self.counts.live_allocs.load(Relaxed), 0);
    assert_eq!(self.counts.live_bytes.load(Relaxed), 0);
    assert_eq!(Arc::strong_count(&self.counts), 1);
  }

  fn assert_same(&self, other: &Self) {
    assert!(Arc::ptr_eq(&self.counts, &other.counts));
  }
}

// SAFETY: Clones share counters and use the same System allocator. Calling
// System directly keeps these requests out of the global allocation count.
unsafe impl Allocator for CountingAlloc {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    let block = System.allocate(layout)?;
    self.counts.alloc_calls.fetch_add(1, Relaxed);
    self.counts.live_allocs.fetch_add(1, Relaxed);
    self.counts.live_bytes.fetch_add(layout.size(), Relaxed);
    Ok(block)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: The caller returns a live System allocation and matching layout.
    unsafe { System.deallocate(ptr, layout) };
    self.counts.dealloc_calls.fetch_add(1, Relaxed);
    self.counts.live_allocs.fetch_sub(1, Relaxed);
    self.counts.live_bytes.fetch_sub(layout.size(), Relaxed);
  }
}

// SAFETY: As above.
unsafe impl SharedAllocator for CountingAlloc {}

#[derive(Clone)]
struct LargeAlloc {
  inner: CountingAlloc,
  _state: [u64; 512],
}

impl Default for LargeAlloc {
  fn default() -> Self {
    const { assert!(size_of::<LargeAlloc>() >= 4096) };
    Self {
      inner: CountingAlloc::default(),
      _state: [0; 512],
    }
  }
}

impl LargeAlloc {
  fn assert_empty(&self) {
    self.inner.assert_empty();
  }
}

#[derive(Default)]
struct PanicCloneAlloc {
  inner: CountingAlloc,
  fail_clone: Arc<AtomicBool>,
}

impl Clone for PanicCloneAlloc {
  fn clone(&self) -> Self {
    assert!(!self.fail_clone.load(Relaxed), "allocator clone");
    Self {
      inner: self.inner.clone(),
      fail_clone: Arc::clone(&self.fail_clone),
    }
  }
}

impl PanicCloneAlloc {
  fn live_allocs(&self) -> usize {
    self.inner.counts.live_allocs.load(Relaxed)
  }

  fn live_bytes(&self) -> usize {
    self.inner.counts.live_bytes.load(Relaxed)
  }

  fn alloc_calls(&self) -> usize {
    self.inner.counts.alloc_calls.load(Relaxed)
  }

  fn assert_empty(&self) {
    self.inner.assert_empty();
    assert_eq!(Arc::strong_count(&self.fail_clone), 1);
  }
}

macro_rules! forward_counting_allocator {
  ($ty:ty) => {
    // SAFETY: Every instance forwards the block and layout unchanged to the
    // same System-backed allocator and shares its allocation counters.
    unsafe impl Allocator for $ty {
      fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.inner.allocate(layout)
      }

      unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller returns a live block with its original layout.
        unsafe { self.inner.deallocate(ptr, layout) }
      }
    }

    // SAFETY: As above. A clone unwinds only where a trie must not make one.
    unsafe impl SharedAllocator for $ty {}
  };
}

forward_counting_allocator!(LargeAlloc);
forward_counting_allocator!(PanicCloneAlloc);

const LONG: &[u8] = b"abcdefghijklmnopqrstuvwxyz/first-long-component";
const SIBLING: &[u8] = b"abcdefghijklmnopqrstuvwxyz/second-long-component";

// The same edits exercise both a working transaction and a local trie.
macro_rules! populate {
  ($t:ident, $alloc:ident) => {{
    $alloc.assert_same($t.allocator());
    assert!($t.is_empty());
    $t.upsert_with(b"absent", |old| old);
    assert!($t.is_empty());
    $t.upsert_with(b"abc", |_| Some(3));
    $t.insert(b"abd", 4);
    $t.insert(b"ab", 2);
    $t.insert(b"a", 1);
    assert_eq!($t.insert(LONG, 5), None);
    $t.upsert_with(SIBLING, |_| Some(6));
    assert_eq!($t.remove(SIBLING), Some(6));
    assert_eq!($t.get(LONG), Some(&5));
    $t.insert(SIBLING, 6);
    assert!($t.delete_exact(SIBLING));
    $t.upsert_with(b"abd", |old| old.map(|v| v + 1));
    assert_eq!($t.get(b"abd"), Some(&5));
    $t.upsert_with(b"abd", |_| None);
    $t.upsert_with(b"abd", |old| old);
    assert!(!$t.contains(b"abd"));
    $t.upsert_with(b"abd", |_| Some(4));

    for i in 0..12u8 {
      $t.insert(&[i], u32::from(i));
    }
    for i in 0..12u8 {
      assert_eq!($t.remove(&[i]), Some(u32::from(i)));
    }
    assert_eq!($t.len(), 5);
  }};
}

// No read asks the allocator of the trie for memory.
macro_rules! check_snapshot {
  ($tree:ident, $alloc:ident) => {{
    $alloc.assert_same($tree.allocator());
    let calls = $alloc.counts.alloc_calls.load(Relaxed);
    assert_eq!($tree.get(b"ab"), Some(&2));
    assert!($tree.contains(LONG));
    assert_eq!($tree.get_ancestor(b"abcx"), Some(&3));
    assert_eq!($tree.strict_ancestor(b"abc"), Some(&2));
    assert!($tree.has_ancestor(b"ax"));
    let (first, val) = $tree.minimum().unwrap();
    assert_eq!((first.as_slice(), *val), (b"a".as_slice(), 1));
    let (last, val) = $tree.maximum().unwrap();
    assert_eq!((last.as_slice(), *val), (b"abd".as_slice(), 4));
    assert_eq!(
      ($tree.first_value(), $tree.last_value()),
      (Some(&1), Some(&4))
    );
    assert!($tree.values().copied().eq([1, 2, 3, 5, 4]));
    assert!($tree.values().rev().copied().eq([4, 5, 3, 2, 1]));
    assert!($tree.ancestors(LONG).copied().eq([1, 2, 3, 5]));
    assert!($tree.descendants(b"ab").copied().eq([3, 5, 4]));
    assert!($tree.descendants(b"ab").rev().copied().eq([4, 5, 3]));
    assert!($tree.descendants_inclusive(b"ab").copied().eq([2, 3, 5, 4]));

    let bounds = (Included(b"ab".as_slice()), Excluded(b"abd".as_slice()));
    assert!(
      $tree
        .range::<[u8], _>(bounds)
        .map(|(_, v)| *v)
        .eq([2, 3, 5])
    );
    assert!(
      $tree
        .range::<[u8], _>(bounds)
        .rev()
        .map(|(_, v)| *v)
        .eq([5, 3, 2])
    );
    assert!($tree.seek_lower_bound(LONG).map(|(_, v)| *v).eq([5, 4]));
    assert!(
      $tree
        .range::<[u8], _>((Unbounded, Included(LONG)))
        .rev()
        .map(|(_, v)| *v)
        .eq([5, 3, 2, 1])
    );
    assert!($tree.walk_prefix(b"ab").map(|(_, v)| *v).eq([2, 3, 5, 4]));
    assert!(
      $tree
        .walk_prefix(b"ab")
        .rev()
        .map(|(_, v)| *v)
        .eq([4, 5, 3, 2])
    );
    assert!(
      $tree
        .walk_prefix_strict(b"ab")
        .map(|(_, v)| *v)
        .eq([3, 5, 4])
    );
    assert!(
      $tree
        .walk_prefix_strict(b"ab")
        .rev()
        .map(|(_, v)| *v)
        .eq([4, 5, 3])
    );
    assert!($tree.walk_prefix(b"abcd").map(|(_, v)| *v).eq([5]));
    assert!($tree.walk_path(LONG).map(|(_, v)| *v).eq([1, 2, 3, 5]));
    assert!(
      $tree
        .walk_path(LONG)
        .rev()
        .map(|(_, v)| *v)
        .eq([5, 3, 2, 1])
    );
    let (key, value): (Vec<u8>, _) = $tree.seek_lower_bound(LONG).next().unwrap();
    assert_eq!($tree.get(&key), Some(value));
    assert_eq!($alloc.counts.alloc_calls.load(Relaxed), calls);
    key
  }};
}

macro_rules! prune {
  ($t:ident, $key:ident, $alloc:ident) => {{
    assert_eq!($t.insert(&$key, 10), Some(5));
    assert!($t.delete_exact(b"abd"));
    let descendants: Vec<u32, CountingAlloc> = $t.drain_descendants(b"ab");
    $alloc.assert_same(descendants.allocator());
    assert_eq!(descendants.as_slice(), &[3, 10]);
    $t.insert(LONG, 11);
    assert_eq!($t.remove_descendants(b"abc"), 1);
    assert_eq!($t.remove(b"ab"), Some(2));
    $t.insert(b"xx", 7);
    $t.insert(b"xy", 8);
    assert_eq!($t.delete_prefix(b"x"), 2);
    $t.insert(b"aa", 9);
    let prefix: Vec<u32, CountingAlloc> = $t.drain_prefix(b"a");
    $alloc.assert_same(prefix.allocator());
    assert_eq!(prefix.as_slice(), &[1, 9]);
    assert!($t.is_empty());
    $t.insert(b"", 12);
    $t.insert(LONG, 13);
    assert_eq!($t.drain_prefix(b"").as_slice(), &[12, 13]);
    assert!($t.is_empty());
  }};
}

#[test]
fn edits_use_only_the_allocator_of_the_trie() {
  let alloc = CountingAlloc::default();
  let mut trie = unsync::Radix::<u8, u32, _>::new_in(alloc.clone());
  assert_eq!(trie.walk_prefix(b"x").count(), 0);
  assert_zero_global_allocs(|| populate!(trie, alloc));
  let snapshot = trie.clone();
  let key = check_snapshot!(snapshot, alloc);
  assert_zero_global_allocs(|| {
    prune!(trie, key, alloc);
    assert_eq!(snapshot.get(LONG), Some(&5));
    trie.insert(LONG, 1);
    trie.clear();
  });
  drop((trie, snapshot));
  alloc.assert_empty();
}

#[test]
fn snapshots_and_commits_use_only_their_allocator() {
  let alloc = CountingAlloc::default();
  let empty = sync::Radix::<u8, u32, _>::new_in(alloc.clone());
  assert_eq!(empty.walk_path(b"x").count(), 0);
  let mut txn = empty.txn();
  assert_zero_global_allocs(|| populate!(txn, alloc));
  let base = txn.commit();

  let snapshot = base.clone();
  let key = check_snapshot!(snapshot, alloc);
  assert_zero_global_allocs(|| {
    let mut txn = base.txn();
    txn.upsert_with(b"ab", |v| v.map(|v| v + 1));
    txn.insert(SIBLING, 6);
    let next = txn.commit();
    assert_eq!(base.get(b"ab"), Some(&2));
    assert_eq!(next.get(b"ab"), Some(&3));

    let mut txn = next.txn();
    txn.clear();
    let cleared = txn.commit();
    assert!(cleared.is_empty());
    let mut txn = snapshot.txn();
    prune!(txn, key, alloc);
    assert!(txn.commit().is_empty());
    assert_eq!(snapshot.get(LONG), Some(&5));
  });
  drop((empty, base, snapshot));
  alloc.assert_empty();
}

#[test]
fn a_trie_and_its_drained_values_can_go_in_another_thread() {
  let alloc = CountingAlloc::default();
  let mut txn = sync::Radix::new_in(alloc.clone()).txn();
  txn.insert(LONG, 7u32);
  let tree = txn.commit();
  let snapshot = tree.clone();

  let drained = std::thread::scope(|scope| {
    let reader = scope.spawn(move || {
      let (key, value) = snapshot.minimum().unwrap();
      assert_eq!((key.as_slice(), *value), (LONG, 7));
    });
    let mut writer = tree.txn();
    writer.insert(LONG, 8);
    drop(tree);
    let drained = writer.drain_prefix(b"");
    drop(writer);
    reader.join().unwrap();
    drained
  });
  alloc.assert_same(drained.allocator());
  assert_eq!(drained.as_slice(), &[8]);
  assert_eq!(alloc.counts.live_allocs.load(Relaxed), 1);
  drop(drained);
  alloc.assert_empty();
}

struct PanicClone;

impl Clone for PanicClone {
  fn clone(&self) -> Self {
    panic!("clone of shared value");
  }
}

#[derive(Clone, Eq, PartialEq)]
struct Component(u8);

impl PartialOrd for Component {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for Component {
  fn cmp(&self, other: &Self) -> Ordering {
    assert!(self.0 != 99 && other.0 != 99, "comparison");
    self.0.cmp(&other.0)
  }
}

#[derive(Clone)]
struct PanicDrop;

impl Drop for PanicDrop {
  fn drop(&mut self) {
    panic!("value drop");
  }
}

fn expect_panic(f: impl FnOnce()) {
  assert!(catch_unwind(AssertUnwindSafe(f)).is_err());
}

// Each shorter prefix splits the root edge, so only teardown recurses deeply.
macro_rules! insert_prefix_chain {
  ($tree:ident, $depth:expr, $leaf:expr) => {{
    let key = vec![b'a'; $depth];
    let mut leaf: Option<PanicDrop> = $leaf;
    for len in (1..=key.len()).rev() {
      assert!($tree.insert(&key[..len], leaf.take()).is_none());
    }
    assert_eq!($tree.len(), key.len());
  }};
}

macro_rules! check_deep_seeks {
  ($tree:ident, $deepest:ident) => {{
    let prev = &$deepest[..$deepest.len() - 1];
    let mut fwd = $tree.seek_lower_bound($deepest.as_slice());
    assert_eq!(fwd.next().unwrap().0.as_slice(), $deepest.as_slice());
    assert!(fwd.next().is_none());

    let mut fwd_excl = $tree.range::<[u8], _>((Excluded(prev), Included($deepest.as_slice())));
    assert_eq!(fwd_excl.next().unwrap().0.as_slice(), $deepest.as_slice());
    assert!(fwd_excl.next().is_none());

    let mut rev = $tree
      .range::<[u8], _>((Unbounded, Included($deepest.as_slice())))
      .rev();
    assert_eq!(rev.next().unwrap().0.as_slice(), $deepest.as_slice());
    assert_eq!(rev.next().unwrap().0.as_slice(), prev);
    drop(rev);

    let mut rev_excl = $tree
      .range::<[u8], _>((Included(prev), Excluded($deepest.as_slice())))
      .rev();
    assert_eq!(rev_excl.next().unwrap().0.as_slice(), prev);
    assert!(rev_excl.next().is_none());
  }};
}

#[test]
fn large_allocator_prefix_teardown_on_small_stack() {
  fn check(depth: usize) {
    let deepest = vec![b'a'; depth];
    let alloc = LargeAlloc::default();
    let mut local = unsync::Radix::new_in(alloc.clone());
    insert_prefix_chain!(local, depth, None);
    check_deep_seeks!(local, deepest);
    local.clear();
    drop(local);
    alloc.assert_empty();

    let mut txn = sync::Radix::new_in(alloc.clone()).txn();
    insert_prefix_chain!(txn, depth, None);
    let shared = txn.commit();
    check_deep_seeks!(shared, deepest);
    drop(shared);
    alloc.assert_empty();
  }

  if cfg!(miri) {
    check(32);
  } else {
    // Retaining one allocator per level would require at least 2 MiB.
    std::thread::Builder::new()
      .stack_size(1024 * 1024)
      .spawn(|| check(512))
      .unwrap()
      .join()
      .unwrap();
  }
}

#[test]
fn large_allocator_prefix_teardown_releases_blocks_on_unwind() {
  let alloc = LargeAlloc::default();
  let mut local = unsync::Radix::new_in(alloc.clone());
  insert_prefix_chain!(local, 32, Some(PanicDrop));
  expect_panic(|| drop(local));
  alloc.assert_empty();

  let mut txn = sync::Radix::new_in(alloc.clone()).txn();
  insert_prefix_chain!(txn, 32, Some(PanicDrop));
  let shared = txn.commit();
  expect_panic(|| drop(shared));
  alloc.assert_empty();
}

// Opening the transaction on an empty snapshot keeps all inserted nodes unique. A value
// of 16 bytes has a node of its own, unlike one of the smaller numbers.
macro_rules! for_both_tries {
  (|$tree:ident, $alloc:ident| $body:block) => {{
    let $alloc = PanicCloneAlloc::default();
    {
      let mut $tree = unsync::Radix::<u8, u128, _>::new_in($alloc.clone());
      $body
    }
    $alloc.assert_empty();

    let $alloc = PanicCloneAlloc::default();
    {
      let mut $tree = sync::Radix::<u8, u128, _>::new_in($alloc.clone()).txn();
      $body
      let len = $tree.len();
      assert_eq!($tree.commit().len(), len);
    }
    $alloc.assert_empty();
  }};
}

#[derive(Clone, Copy)]
enum Removal {
  DeleteExact,
  Remove,
  Upsert,
  TryUpsert,
  Unwind,
}

const REMOVALS: [Removal; 5] = [
  Removal::DeleteExact,
  Removal::Remove,
  Removal::Upsert,
  Removal::TryUpsert,
  Removal::Unwind,
];

macro_rules! remove_entry {
  ($tree:ident, $method:expr, $key:expr, $value:expr) => {
    match $method {
      Removal::DeleteExact => assert!($tree.delete_exact($key)),
      Removal::Remove => assert_eq!($tree.remove($key), Some($value)),
      Removal::Upsert => $tree.upsert_with($key, |old| {
        assert_eq!(old, Some($value));
        None
      }),
      Removal::TryUpsert => {
        let result = $tree.try_upsert_with($key, |old| {
          assert_eq!(old, Some($value));
          None
        });
        assert_eq!(result, Ok(()));
      }
      Removal::Unwind => expect_panic(|| $tree.upsert_with($key, |_| panic!("callback"))),
    }
  };
}

#[test]
fn a_number_needs_no_block() {
  let alloc = PanicCloneAlloc::default();
  {
    let mut tree = unsync::Radix::<u8, u64, _>::new_in(alloc.clone());
    for i in 0..4 {
      tree.insert(&[i], 1);
    }
    // The first node has room for four edges.
    assert_eq!((alloc.live_allocs(), alloc.alloc_calls()), (1, 1));
    // The value goes into a node with the longer key, and back into the edge without it.
    tree.insert(&[0, 0], 2);
    assert_eq!((alloc.live_allocs(), alloc.alloc_calls()), (2, 2));
    alloc.fail_clone.store(true, Relaxed);
    assert_eq!(tree.remove(&[0, 0]), Some(2));
    assert_eq!((alloc.live_allocs(), alloc.alloc_calls()), (1, 2));
    assert_eq!(tree.get(&[0]), Some(&1));
    for i in 0..4 {
      assert_eq!(tree.remove(&[i]), Some(1));
    }
    assert_eq!((alloc.live_allocs(), alloc.alloc_calls()), (0, 2));
  }
  alloc.fail_clone.store(false, Relaxed);
  alloc.assert_empty();
}

#[test]
fn a_removal_from_a_wide_node_does_not_clone_the_allocator() {
  for method in REMOVALS {
    for_both_tries!(|tree, alloc| {
      for i in 0..9 {
        tree.insert(&[i], u128::from(i));
      }
      let live = alloc.live_allocs();
      let calls = alloc.alloc_calls();
      alloc.fail_clone.store(true, Relaxed);
      remove_entry!(tree, method, &[4], 4);
      assert_eq!(tree.len(), 8);
      assert_eq!(alloc.live_allocs(), live - 1); // the leaf
      assert_eq!(alloc.alloc_calls(), calls);
      for i in 0..9 {
        assert_eq!(tree.get(&[i]), (i != 4).then_some(&u128::from(i)));
      }
    });
  }
}

#[test]
fn clearing_wide_descendants_keeps_prefix_without_cloning_allocator() {
  for_both_tries!(|tree, alloc| {
    tree.insert(b"p", 42);
    tree.insert(b"q", 43);
    for i in 0..9 {
      tree.insert(&[b'p', i], u128::from(i));
    }
    let live = alloc.live_allocs();
    let calls = alloc.alloc_calls();
    alloc.fail_clone.store(true, Relaxed);
    assert_eq!(tree.remove_descendants(b"p"), 9);
    assert_eq!(tree.len(), 2);
    assert_eq!(tree.get(b"p"), Some(&42));
    assert_eq!(tree.get(b"q"), Some(&43));
    for i in 0..9 {
      assert_eq!(tree.get(&[b'p', i]), None);
    }
    assert_eq!(tree.remove_descendants(b"p"), 0);
    assert_eq!(alloc.live_allocs(), live - 9); // the leaves
    assert_eq!(alloc.alloc_calls(), calls);
  });
}

#[test]
fn mid_edge_removal_and_prefix_misses_do_not_clone_allocator() {
  for_both_tries!(|tree, alloc| {
    tree.insert(b"abc", 1);
    tree.insert(b"axy", 2);
    tree.insert(b"other", 3);
    alloc.fail_clone.store(true, Relaxed);
    assert_eq!(tree.remove_descendants(b"az"), 0);
    assert_eq!(tree.delete_prefix(b"az"), 0);
    assert_eq!(tree.remove_descendants(b"ab"), 1);
    assert_eq!(tree.get(b"abc"), None);
    assert_eq!(tree.get(b"axy"), Some(&2));
    assert_eq!(tree.delete_prefix(b"ax"), 1);
    assert_eq!(tree.get(b"axy"), None);
    assert_eq!(tree.get(b"other"), Some(&3));
    assert_eq!(tree.len(), 1);
  });
}

#[test]
fn unary_merges_move_labels_without_cloning_allocator() {
  for method in REMOVALS {
    for (head, tail) in [(6, 10), (10, 10), (20, 10)] {
      let prefix = &LONG[..head];
      let full = &LONG[..head + tail];
      for_both_tries!(|tree, alloc| {
        tree.insert(prefix, 1);
        tree.insert(full, 2);
        let calls = alloc.alloc_calls();
        alloc.fail_clone.store(true, Relaxed);
        remove_entry!(tree, method, prefix, 1);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree.get(prefix), None);
        assert_eq!(tree.get(full), Some(&2));
        assert_eq!(alloc.alloc_calls(), calls + usize::from(head + tail > 16));
      });
    }
  }
}

/// Each round leaves a short key, which begins like a long one that goes again.
#[test]
fn a_long_key_that_goes_leaves_no_memory_behind() {
  let rounds = if cfg!(miri) { 4u8 } else { 100 };
  let len = if cfg!(miri) { 1 << 12 } else { 1 << 16 };
  for_both_tries!(|tree, alloc| {
    for round in 0..rounds {
      let long = vec![round; len];
      tree.insert(long.as_slice(), 1);
      tree.insert(&[round, u8::MAX], 2);
      assert_eq!(tree.remove(long.as_slice()), Some(1));
      let (left, held) = (tree.len(), alloc.live_bytes());
      assert_eq!(left, usize::from(round) + 1);
      assert!(held <= 1024 + 256 * left, "{held} bytes for {left} keys");
    }
  });
}

/// Each of the prefixes cuts the label of what is left of the long key.
#[test]
fn the_prefixes_of_a_long_key_do_not_multiply_its_memory() {
  let len = if cfg!(miri) { 1 << 11 } else { 1 << 13 };
  let count = if cfg!(miri) { 16 } else { 128 };
  let key = vec![7u8; len];
  for from_the_shortest in [true, false] {
    for_both_tries!(|tree, alloc| {
      tree.insert(key.as_slice(), 0);
      let mut needed = len;
      for i in 1..=count {
        let end = if from_the_shortest { i } else { count + 1 - i };
        tree.insert(&key[..end], 1);
        needed += end;
      }
      let held = alloc.live_bytes();
      assert!(held <= 4 * needed, "{held} bytes for {needed} of keys");
    });
  }
}

#[test]
fn exact_lookup_matches_each_component_once_on_a_single_path() {
  struct CellKey([(u8, Cell<usize>); 4]);

  impl iradix::RadixKey for CellKey {
    type Stored = u8;
    type Component<'a> = &'a (u8, Cell<usize>);
    type Iter<'a> = core::slice::Iter<'a, (u8, Cell<usize>)>;

    fn components(&self) -> Self::Iter<'_> {
      self.0.iter()
    }

    // The search for an edge asks for the byte, and the rest of its label compares.
    fn to_stored(c: Self::Component<'_>) -> u8 {
      c.1.set(c.1.get() + 1);
      c.0
    }

    fn compare(owned: &u8, walked: Self::Component<'_>) -> Ordering {
      walked.1.set(walked.1.get() + 1);
      owned.cmp(&walked.0)
    }
  }

  for_both_tries!(|tree, alloc| {
    tree.insert(b"", 0);
    tree.insert(b"a", 1);
    tree.insert(b"abcd", 2);
    let key = CellKey(b"abcd".map(|byte| (byte, Cell::new(0))));
    alloc.fail_clone.store(true, Relaxed);
    assert_zero_global_allocs(|| {
      assert_eq!(tree.get(b""), Some(&0));
      assert_eq!(tree.get(b"a"), Some(&1));
      assert_eq!(tree.get(&key), Some(&2));
      assert!(key.0.iter().all(|(_, calls)| calls.get() == 1));
      assert_eq!(tree.get(b"ab"), None);
      assert_eq!(tree.get(b"abxd"), None);
      assert_eq!(tree.get(b"abcde"), None);
    });
  });
}

#[cfg(feature = "std")]
#[test]
fn path_lookup_matches_normalized_components_without_allocating() {
  use std::path::Path;

  let mut tree = unsync::Radix::new();
  tree.insert(Path::new("a"), 1);
  tree.insert(Path::new("a/b/c/d"), 2);
  assert_zero_global_allocs(|| {
    assert_eq!(tree.get(Path::new("a//b/./c/d")), Some(&2));
    assert_eq!(tree.get(Path::new("a/b")), None);
    assert_eq!(tree.get(Path::new("a/b/x/d")), None);
    assert_eq!(tree.get(Path::new("./a/b/c/d")), None);
  });
}

macro_rules! check_comparison_panic {
  ($t:ident) => {{
    let key = [1; 32].map(Component);
    $t.insert(&key, 1);
    let mut different = key.clone();
    different[24] = Component(99);
    expect_panic(|| {
      $t.insert(&different, 2);
    });
    assert_eq!($t.len(), 1);
    assert_eq!($t.get(&key), Some(&1));
  }};
}

#[test]
fn local_unwind_releases_blocks() {
  let alloc = CountingAlloc::default();
  {
    let mut t = unsync::Radix::new_in(alloc.clone());
    t.insert(LONG, PanicClone);
    let snapshot = t.clone();
    expect_panic(|| {
      t.insert(LONG, PanicClone);
    });
    assert!(t.contains(LONG) && snapshot.contains(LONG));
  }
  alloc.assert_empty();

  {
    let mut t = unsync::Radix::new_in(alloc.clone());
    check_comparison_panic!(t);
  }
  alloc.assert_empty();

  let mut t = unsync::Radix::new_in(alloc.clone());
  t.insert(LONG, PanicDrop);
  expect_panic(|| drop(t));
  alloc.assert_empty();
}

#[test]
fn shared_unwind_releases_blocks() {
  let alloc = CountingAlloc::default();
  {
    let mut t = sync::Radix::new_in(alloc.clone()).txn();
    t.insert(LONG, PanicClone);
    let snapshot = t.commit();
    let mut t = snapshot.txn();
    expect_panic(|| {
      t.insert(LONG, PanicClone);
    });
    assert!(t.contains(LONG) && snapshot.contains(LONG));
  }
  alloc.assert_empty();

  {
    let mut t = sync::Radix::new_in(alloc.clone()).txn();
    check_comparison_panic!(t);
  }
  alloc.assert_empty();

  let mut t = sync::Radix::new_in(alloc.clone()).txn();
  t.insert(LONG, PanicDrop);
  let tree = t.commit();
  expect_panic(|| drop(tree));
  alloc.assert_empty();
}

struct NoCloneAlloc;

#[derive(Clone)]
struct NonSyncAlloc {
  _local: Rc<()>,
}

macro_rules! system_allocator {
  ($ty:ty) => {
    // SAFETY: All instances delegate unchanged to the same System allocator.
    unsafe impl Allocator for $ty {
      fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        System.allocate(layout)
      }

      unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller returns a live System block and its layout.
        unsafe { System.deallocate(ptr, layout) }
      }
    }
  };
}

system_allocator!(NoCloneAlloc);
system_allocator!(NonSyncAlloc);

// A satisfied bound selects the inherent constant in preference to the
// blanket fallback. Check both directions for each auto trait independently.
struct Traits<T>(PhantomData<T>);

trait Fallback {
  const SEND: bool = false;
  const SYNC: bool = false;
}

impl<T> Fallback for Traits<T> {}

impl<T: Send> Traits<T> {
  const SEND: bool = true;
}

impl<T: Sync> Traits<T> {
  const SYNC: bool = true;
}

const _: () = {
  type Tree = sync::Radix<u8, u32, CountingAlloc>;
  type Txn = sync::Txn<u8, u32, CountingAlloc>;
  type Confined = sync::Radix<u8, u32, NonSyncAlloc>;
  type Local = unsync::Radix<u8, u32, Global>;
  type CustomLocal = unsync::Radix<u8, u32, CountingAlloc>;
  assert!(size_of::<CountingAlloc>() >= 64);
  assert!(Traits::<Tree>::SEND && Traits::<Tree>::SYNC);
  assert!(Traits::<Txn>::SEND && Traits::<Txn>::SYNC);
  assert!(!Traits::<Confined>::SEND && !Traits::<Confined>::SYNC);
  assert!(!Traits::<Local>::SEND && !Traits::<Local>::SYNC);
  assert!(!Traits::<CustomLocal>::SEND && !Traits::<CustomLocal>::SYNC);
};

#[test]
fn boxed_str_with_custom_allocator_is_a_key() {
  fn boxed_str_in<A: Allocator>(s: &str, alloc: A) -> Box<str, A> {
    let mut bytes = Vec::with_capacity_in(s.len(), alloc);
    bytes.extend_from_slice(s.as_bytes());
    let (ptr, alloc) = Box::into_raw_with_allocator(bytes.into_boxed_slice());
    // SAFETY: `s.as_bytes()` is valid UTF-8, `str` shares `[u8]`'s layout and
    // slice-length metadata, and `ptr` came from `Box::into_raw_with_allocator` with `alloc`.
    unsafe { Box::from_raw_in(ptr as *mut str, alloc) }
  }

  let key_alloc = CountingAlloc::default();
  let tree_alloc = CountingAlloc::default();
  assert_zero_global_allocs(|| {
    let k1 = boxed_str_in("alpha", key_alloc.clone());
    let k2 = boxed_str_in("alphabet", key_alloc.clone());
    let mut local = unsync::Radix::<Utf8, u32, _>::new_in(tree_alloc.clone());
    local.insert(&k1, 1);
    local.insert(&k2, 2);
    assert_eq!(local.get(&k1), Some(&1));
    assert_eq!(local.get("alpha"), Some(&1));
    assert_eq!(local.get_ancestor(&k2), Some(&2));
    assert_eq!(local.remove(&k1), Some(1));

    let mut txn = sync::Radix::<Utf8, u32, _>::new_in(tree_alloc.clone()).txn();
    txn.insert(&k2, 3);
    let shared = txn.commit();
    assert_eq!(shared.get(&k2), Some(&3));
  });
  key_alloc.assert_empty();
  tree_alloc.assert_empty();
}

#[test]
fn borrowed_key_lookup_and_prefix_walk_allocate_zero_components() {
  let alloc = CountingAlloc::default();
  let mut local = unsync::Radix::<String, u32, _>::new_in(alloc.clone());
  local.insert(BorrowedKey::new(&["api", "v1"]), 1);
  local.insert(BorrowedKey::new(&["api", "v1", "users"]), 2);
  local.insert(BorrowedKey::new(&["api", "v1", "posts"]), 3);
  local.insert(BorrowedKey::new(&["api", "v2"]), 4);

  let mut txn = sync::Radix::<Box<str>, u32, _>::new_in(alloc.clone()).txn();
  txn.insert(BorrowedKey::new(&["api", "v1"]), 10);
  txn.insert(BorrowedKey::new(&["api", "v1", "users"]), 20);
  txn.insert(BorrowedKey::new(&["api", "v1", "posts"]), 30);
  txn.insert(BorrowedKey::new(&["api", "v2"]), 40);
  let shared = txn.commit();

  let cow_hit = [Cow::Borrowed("api"), Cow::Borrowed("v1")];
  let cow_miss = [Cow::Borrowed("api"), Cow::Borrowed("v9")];

  // Exact lookups, ancestor matches, and absent removals perform 0 allocations anywhere.
  let calls_before_lookups = alloc.counts.alloc_calls.load(Relaxed);
  assert_zero_global_allocs(|| {
    assert_eq!(
      local.get(BorrowedKey::new(&["api", "v1", "users"])),
      Some(&2)
    );
    assert!(local.contains(BorrowedKey::new(&cow_hit)));
    assert_eq!(local.get(BorrowedKey::new(&cow_miss)), None);
    assert_eq!(
      local.get_ancestor(BorrowedKey::new(&["api", "v1", "missing"])),
      Some(&1)
    );
    assert_eq!(
      local.strict_ancestor(BorrowedKey::new(&["api", "v1", "users"])),
      Some(&1)
    );
    assert!(local.has_ancestor(BorrowedKey::new(&["api", "v1", "extra"])));
    assert_eq!(local.remove(BorrowedKey::new(&cow_miss)), None);
    assert!(!local.delete_exact(BorrowedKey::new(&cow_miss)));
    assert_eq!(local.delete_prefix(BorrowedKey::new(&cow_miss)), 0);
    assert_eq!(local.remove_descendants(BorrowedKey::new(&cow_miss)), 0);

    assert_eq!(
      shared.get(BorrowedKey::new(&["api", "v1", "users"])),
      Some(&20)
    );
    assert!(shared.contains(BorrowedKey::new(&cow_hit)));
    assert_eq!(shared.get(BorrowedKey::new(&cow_miss)), None);
    assert_eq!(
      shared.get_ancestor(BorrowedKey::new(&["api", "v1", "missing"])),
      Some(&10)
    );
    assert_eq!(
      shared.strict_ancestor(BorrowedKey::new(&["api", "v1", "users"])),
      Some(&10)
    );
    assert!(shared.has_ancestor(BorrowedKey::new(&["api", "v1", "extra"])));
  });
  assert_eq!(alloc.counts.alloc_calls.load(Relaxed), calls_before_lookups);

  // Prefix and ancestor walks ask nothing of `alloc`.
  {
    assert!(
      local
        .descendants(BorrowedKey::new(&["api", "v1"]))
        .copied()
        .eq([3, 2])
    );
    assert!(
      local
        .descendants_inclusive(BorrowedKey::new(&cow_hit))
        .copied()
        .eq([1, 3, 2])
    );
    assert!(
      local
        .descendants(BorrowedKey::new(&["api", "v1"]))
        .rev()
        .copied()
        .eq([2, 3])
    );
    assert!(
      local
        .ancestors(BorrowedKey::new(&["api", "v1", "users"]))
        .copied()
        .eq([1, 2])
    );

    assert!(
      shared
        .descendants(BorrowedKey::new(&["api", "v1"]))
        .copied()
        .eq([30, 20])
    );
    assert!(
      shared
        .descendants_inclusive(BorrowedKey::new(&cow_hit))
        .copied()
        .eq([10, 30, 20])
    );
    assert!(
      shared
        .descendants(BorrowedKey::new(&["api", "v1"]))
        .rev()
        .copied()
        .eq([20, 30])
    );
    assert!(
      shared
        .ancestors(BorrowedKey::new(&["api", "v1", "users"]))
        .copied()
        .eq([10, 20])
    );
  }
  assert_eq!(alloc.counts.alloc_calls.load(Relaxed), calls_before_lookups);

  drop((local, shared));
  alloc.assert_empty();
}

#[test]
fn defaults_infer_global() {
  let mut local = unsync::Radix::default();
  local.insert(b"key", 1u32);
  assert_eq!(local.get(b"key"), Some(&1));

  let shared = sync::Radix::default();
  let mut txn = shared.txn();
  txn.insert(b"key", 2u32);
  assert_eq!(txn.commit().get(b"key"), Some(&2));
}

macro_rules! check_borrowed_reads {
  ($t:ident) => {{
    let _: &NoCloneAlloc = $t.allocator();
    assert_eq!($t.len(), 0);
    assert!($t.is_empty());
    assert!($t.get(b"key").is_none());
    assert!(!$t.contains(b"key"));
    assert!($t.get_ancestor(b"key").is_none());
    assert!($t.strict_ancestor(b"key").is_none());
    assert!(!$t.has_ancestor(b"key"));
    assert!($t.minimum().is_none() && $t.maximum().is_none());
    assert_eq!($t.iter().len() + $t.keys().len() + $t.values().len(), 0);
    assert!($t.range::<[u8], _>(..).next().is_none());
    assert!($t.values_range::<[u8], _>(..).next_back().is_none());
    assert!($t.descendants(b"key").next().is_none());
    assert_eq!($t.ancestors(b"key").len() + $t.walk_path(b"key").len(), 0);
  }};
}

#[test]
fn reads_do_not_require_a_clone_of_the_allocator() {
  // This allocator is no `SharedAllocator`, but a reference to it is one.
  const LOCAL: unsync::Radix<u8, u32, &NoCloneAlloc> = unsync::Radix::new_in(&NoCloneAlloc);
  let mut local = LOCAL;
  check_borrowed_reads!(local);
  local.clear();

  const SHARED: sync::Radix<u8, u32, &NoCloneAlloc> = sync::Radix::new_in(&NoCloneAlloc);
  let shared = SHARED;
  check_borrowed_reads!(shared);

  // Type-check that these functions ask for no more than an allocator.
  let _check_local = |mut local: unsync::Radix<u8, u32, NoCloneAlloc>| {
    check_borrowed_reads!(local);
    local.clear();
  };
  let _check_txn = |mut txn: sync::Txn<u8, u32, NoCloneAlloc>| {
    check_borrowed_reads!(txn);
    txn.clear();
    let shared: sync::Radix<u8, u32, NoCloneAlloc> = txn.commit();
    check_borrowed_reads!(shared);
  };
}

macro_rules! check_iterators_in_custom_alloc {
  ($tree:ident, $alloc:ident) => {{
    let calls = $alloc.counts.alloc_calls.load(Relaxed);
    let mut from_for = Vec::new();
    for (k, &v) in &$tree {
      from_for.push((k, v));
    }
    assert_eq!(from_for.len(), 5);

    let mut keys = $tree.keys();
    let keys_clone = keys.clone();
    let first_key = keys.next().unwrap();
    let last_key = keys.next_back().unwrap();
    assert_eq!(first_key.as_slice(), b"a");
    assert_eq!(last_key.as_slice(), b"abd");
    assert_eq!(keys.count(), 3);
    assert_eq!(keys_clone.rev().count(), 5);

    // `Values`: exact size, double-ended, fold/rfold, clone.
    let mut vals = $tree.values();
    assert_eq!(vals.len(), 5);
    assert_eq!(vals.next(), Some(&1));
    assert_eq!(vals.next_back(), Some(&4));
    assert_eq!(vals.len(), 3);
    let vals_clone = vals.clone();
    assert_eq!(vals.fold(0u32, |a, &v| a * 10 + v), 235);
    assert_eq!(vals_clone.rfold(0u32, |a, &v| a * 10 + v), 532);

    let mut rvals = $tree.values().rev();
    assert_eq!(rvals.len(), 5);
    assert_eq!(rvals.next(), Some(&4));
    assert_eq!(rvals.clone().count(), 4);
    assert_eq!(rvals.fold(0u32, |a, &v| a * 10 + v), 5321);

    // `Ancestors` and `PathEntries`: `Clone`, `DoubleEnded`, `ExactSize`, `nth`/`nth_back`.
    let mut anc = $tree.ancestors(LONG);
    assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&1, &2, &3, &5]);
    let anc_clone = anc.clone();
    assert_eq!(anc.next(), Some(&1));
    assert_eq!(anc.next_back(), Some(&5));
    assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&2, &3]);
    assert_eq!(anc.len(), 2);
    assert_eq!(anc_clone.len(), 4);

    let mut path = $tree.walk_path(LONG);
    assert_eq!(path.len(), 4);
    let mut path_clone = path.clone();
    let (pk0, pv0) = path.next().unwrap();
    assert_eq!((pk0.as_slice(), *pv0), (b"a".as_slice(), 1));
    let (pkl, pvl) = path.next_back().unwrap();
    assert_eq!((pkl.as_slice(), *pvl), (LONG, 5));
    assert_eq!(path.len(), 2);
    assert_eq!(path_clone.nth(1).unwrap().1, &2);
    let zero = 0usize;
    assert_eq!(path_clone.nth_back(zero).unwrap().1, &5);
    assert_eq!(path_clone.count(), 1);

    // `Range` and `Descendants`: double-ended, `Clone`.
    let mut rng = $tree.range::<[u8], _>((Included(b"ab".as_slice()), Excluded(b"abd".as_slice())));
    let rng_clone = rng.clone();
    assert_eq!(rng.next().unwrap().1, &2);
    assert_eq!(rng.next_back().unwrap().1, &5);
    assert_eq!(rng.next().unwrap().1, &3);
    assert!(rng.next().is_none());
    assert!(rng.next_back().is_none());
    assert_eq!(rng_clone.rev().count(), 3);

    let mut pref = $tree.walk_prefix(b"ab".as_slice());
    assert_eq!(pref.next_back().unwrap().1, &4);
    assert_eq!(pref.next().unwrap().1, &2);
    assert_eq!(pref.clone().rfold(0u32, |a, (_, &v)| a * 10 + v), 53);
    assert_eq!(pref.fold(0u32, |a, (_, &v)| a * 10 + v), 35);

    let rrng = $tree
      .range::<[u8], _>((Included(b"ab".as_slice()), Excluded(b"abd".as_slice())))
      .rev();
    assert_eq!(rrng.clone().count(), 3);
    assert_eq!(rrng.fold(0u32, |a, (_, &v)| a * 10 + v), 532);

    let desc = $tree.descendants(b"ab".as_slice());
    assert_eq!(desc.clone().count(), 3);
    assert_eq!(desc.fold(0u32, |a, &v| a * 10 + v), 354);

    let rdesc = $tree.descendants(b"ab".as_slice()).rev();
    assert_eq!(rdesc.clone().count(), 3);
    assert_eq!(rdesc.fold(0u32, |a, &v| a * 10 + v), 453);
    assert_eq!($alloc.counts.alloc_calls.load(Relaxed), calls);
  }};
}

#[test]
fn iterators_ask_nothing_of_the_allocator_of_the_trie() {
  let alloc = CountingAlloc::default();
  let mut local = unsync::Radix::<u8, u32, _>::new_in(alloc.clone());
  populate!(local, alloc);
  check_iterators_in_custom_alloc!(local, alloc);

  let mut txn = sync::Radix::<u8, u32, _>::new_in(alloc.clone()).txn();
  populate!(txn, alloc);
  let shared = txn.commit();
  check_iterators_in_custom_alloc!(shared, alloc);
  drop((local, shared));
  alloc.assert_empty();
}

/// The global allocations that `run` makes in this thread.
fn global_allocs(run: impl FnOnce()) -> usize {
  GLOBAL_ALLOCS.set(0);
  TRACK_DEPTH.set(1);
  run();
  TRACK_DEPTH.set(0);
  GLOBAL_ALLOCS.get()
}

#[test]
fn a_cursor_allocates_a_stack_and_a_key_buffer() {
  let mut wide = unsync::Radix::<u32, u64>::new();
  for i in 0..if cfg!(miri) { 50 } else { 5000 } {
    wide.insert(&[i, i], u64::from(i));
  }
  let from = [20, 0];
  // The third one is the key that is given back.
  let allocs = global_allocs(|| {
    let (key, value) = wide.range(from..).next().unwrap();
    assert_eq!((key.as_slice(), value), ([20, 20].as_slice(), &20));
  });
  assert_eq!(allocs, 3);
  let allocs = global_allocs(|| {
    let mut values = wide.values_range(from..);
    assert_eq!(values.next(), Some(&20));
  });
  assert_eq!(allocs, 1);

  // Lent keys come from the buffer. It grows now and then, but not for each entry.
  let mut deep = unsync::Radix::<u8, u64>::new();
  for i in 0..if cfg!(miri) { 64u64 } else { 4096 } {
    deep.insert(&i, i);
  }
  let allocs = global_allocs(|| {
    let mut entries = deep.iter();
    while let Some((key, value)) = entries.next_ref() {
      assert_eq!(key, value.to_be_bytes());
    }
  });
  assert!(allocs <= 4, "{allocs} allocations");
  // What is left out or only counted needs no key.
  assert_eq!(
    global_allocs(|| assert_eq!(deep.iter().count(), deep.len())),
    0
  );
  let allocs = global_allocs(|| assert_eq!(deep.range::<[u8], _>(..).count(), deep.len()));
  assert!(allocs <= 4, "{allocs} allocations");
  let allocs = global_allocs(|| {
    let (key, value) = deep.iter().nth(40).unwrap();
    assert_eq!(
      (key.as_slice(), *value),
      (40u64.to_be_bytes().as_slice(), 40)
    );
    assert_eq!(
      deep.keys().nth_back(3).unwrap(),
      (deep.len() as u64 - 4).to_be_bytes()
    );
  });
  assert!(allocs <= 8, "{allocs} allocations");
  // A scan of ten from the middle.
  let allocs = global_allocs(|| {
    let values = deep.values_range(60u64..).take(10);
    assert!(values.copied().eq(60..if cfg!(miri) { 64 } else { 70 }));
  });
  assert!(allocs <= 2, "{allocs} allocations");
}

#[test]
fn a_scan_uses_the_memory_of_the_last_one() {
  let (alloc, memory) = (CountingAlloc::default(), CountingAlloc::default());
  let mut trie = sync::Radix::<u8, u64, _>::new_in(alloc.clone());
  for i in 0..if cfg!(miri) { 50u64 } else { 1000 } {
    trie.insert(&i, i);
  }
  let calls = || [&alloc, &memory].map(|alloc| alloc.counts.alloc_calls.load(Relaxed));

  let mut scratch = Scratch::new_in(memory.clone());
  let mut scan_all = || {
    let mut scan = trie.scan(10u64.., &mut scratch).unwrap();
    for expected in 10..trie.len() as u64 {
      let entry = scan.try_next().unwrap();
      assert_eq!(entry, Some((expected.to_be_bytes().as_slice(), &expected)));
    }
    assert_eq!(scan.try_next(), Ok(None));
    drop(scan);

    let mut scan = trie.scan_prefix([0u8; 7].as_slice(), &mut scratch).unwrap();
    for expected in (0..trie.len().min(256) as u64).rev() {
      let entry = scan.try_next_back().unwrap();
      assert_eq!(entry, Some((expected.to_be_bytes().as_slice(), &expected)));
    }
    assert_eq!(scan.try_next_back(), Ok(None));
  };
  assert_zero_global_allocs(|| {
    let [edits, none] = calls();
    assert_eq!(none, 0);
    scan_all();
    let after_one = calls();
    assert_eq!(after_one[0], edits);
    assert!(after_one[1] <= 8, "{after_one:?}");
    for _ in 0..3 {
      scan_all();
    }
    assert_eq!(calls(), after_one);
  });
  drop((trie, scratch));
  alloc.assert_empty();
  memory.assert_empty();
}

/// Finds no room at the allocation that the number counts down to.
#[derive(Clone, Copy)]
struct Full<'a>(&'a Cell<usize>);

// SAFETY: All clones forward to System, which knows nothing of the number.
unsafe impl Allocator for Full<'_> {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    let left = self.0.get();
    self.0.set(left.saturating_sub(1));
    if left == 1 {
      return Err(AllocError);
    }
    System.allocate(layout)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: The caller returns a live System allocation with its layout.
    unsafe { System.deallocate(ptr, layout) }
  }
}

#[test]
fn a_scan_loses_no_entry_when_there_is_no_room() {
  let mut trie = unsync::Radix::<u8, usize>::new();
  let key: Vec<u8> = (0..40).collect();
  for len in 0..=key.len() {
    trie.insert(&key[..len], len);
  }

  // One allocation after the other fails, until there are no more of them.
  for at in 1.. {
    let left = Cell::new(at);
    let mut scratch = Scratch::new_in(Full(&left));
    let range = (Included(&key[..20]), Unbounded);
    let mut failures = 0;
    if trie.scan::<[u8], _, _>(range, &mut scratch).is_err() {
      failures += 1;
    }
    let mut scan = trie.scan::<[u8], _, _>(range, &mut scratch).unwrap();
    let mut expected = 20..=key.len();
    while !expected.is_empty() {
      match scan.try_next() {
        Ok(entry) => {
          let len = expected.next().unwrap();
          assert_eq!(entry, Some((&key[..len], &len)));
        }
        Err(AllocError) => failures += 1,
      }
      match scan.try_next_back() {
        Ok(entry) => {
          let len = expected.next_back();
          let entry = entry.map(|(key, len)| (key.len(), *len));
          assert_eq!(entry, len.map(|len| (len, len)));
        }
        Err(AllocError) => failures += 1,
      }
    }
    assert_eq!(
      (scan.try_next(), failures),
      (Ok(None), usize::from(left.get() == 0))
    );
    if failures == 0 {
      assert!(at > 6, "only {at} allocations");
      return;
    }
  }
}

#[test]
fn removing_the_last_entry_under_a_snapshot_needs_no_room() {
  macro_rules! check {
    ($mod:ident, $val:ty, $mk:path) => {{
      let keys: [&[u8]; 3] = [b"", b"a", LONG];
      for key in keys {
        // `try_remove`
        let left = Cell::new(0);
        let full = Full(&left);
        let mut trie = $mod::Radix::<u8, $val, _>::new_in(&full);
        assert_eq!(trie.insert(key, $mk(7)), None);
        let snap = trie.clone();
        left.set(1);
        assert_eq!(trie.try_remove(b"absent"), Ok(None));
        assert_eq!(trie.len(), 1);
        assert_eq!(trie.try_remove(key), Ok(Some($mk(7))));
        assert_eq!(left.get(), 1, "must not allocate on last-entry try_remove");
        assert!(trie.is_empty());
        assert_eq!(snap.len(), 1);
        assert_eq!(snap.get(key), Some(&$mk(7)));

        // `try_delete_exact`
        let left = Cell::new(0);
        let full = Full(&left);
        let mut trie = $mod::Radix::<u8, $val, _>::new_in(&full);
        assert_eq!(trie.insert(key, $mk(9)), None);
        let snap = trie.clone();
        left.set(1);
        assert_eq!(trie.try_delete_exact(b"absent"), Ok(false));
        assert_eq!(trie.len(), 1);
        assert_eq!(trie.try_delete_exact(key), Ok(true));
        assert_eq!(
          left.get(),
          1,
          "must not allocate on last-entry try_delete_exact"
        );
        assert!(trie.is_empty());
        assert_eq!(snap.len(), 1);
        assert_eq!(snap.get(key), Some(&$mk(9)));

        // `try_upsert_with` removing the last entry
        let left = Cell::new(0);
        let full = Full(&left);
        let mut trie = $mod::Radix::<u8, $val, _>::new_in(&full);
        assert_eq!(trie.insert(key, $mk(11)), None);
        let snap = trie.clone();
        left.set(1);
        assert_eq!(trie.try_upsert_with(b"absent", |old| old), Ok(()));
        assert_eq!(trie.len(), 1);
        let mut seen = None;
        assert_eq!(
          trie.try_upsert_with(key, |old| {
            seen = old;
            None
          }),
          Ok(())
        );
        assert_eq!(
          left.get(),
          1,
          "must not allocate on last-entry try_upsert_with"
        );
        assert_eq!(seen, Some($mk(11)));
        assert!(trie.is_empty());
        assert_eq!(snap.len(), 1);
        assert_eq!(snap.get(key), Some(&$mk(11)));
      }
    }};
  }

  check!(unsync, usize, core::convert::identity);
  check!(unsync, Box<usize>, Box::new);
  check!(sync, usize, core::convert::identity);
  check!(sync, Box<usize>, Box::new);
}

/// What an [`Arena`] does when somebody asks for a block.
#[derive(Clone, Copy)]
enum Answer {
  Block,
  Error,
  Panic,
}

/// Gives the same answer until there is another one in the cell.
struct Arena<'a>(&'a Cell<Answer>);

// SAFETY: It forwards to System, which knows nothing of the answer. It can unwind, which the
// trait forbids: no trie may be left behind then that is not right.
unsafe impl Allocator for Arena<'_> {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    match self.0.get() {
      Answer::Block => System.allocate(layout),
      Answer::Error => Err(AllocError),
      Answer::Panic => panic!("allocation"),
    }
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: The caller returns a live System allocation with its layout.
    unsafe { System.deallocate(ptr, layout) }
  }
}

/// Without the value at `users`, the edge to it takes over the one below. Their labels need a
/// buffer then, for which a full arena has no room. An update needs none.
#[test]
fn a_value_can_change_in_a_full_arena() {
  macro_rules! check {
    ($mod:ident) => {{
      let answer = Cell::new(Answer::Block);
      let arena = Arena(&answer);
      let mut trie = $mod::Radix::<u8, Box<usize>, _>::new_in(&arena);
      trie.insert(b"users", Box::new(1));
      trie.insert(b"users/alice/settings", Box::new(7));

      answer.set(Answer::Error);
      let next = |old: Option<Box<usize>>| old.map(|number| Box::new(*number + 1));
      trie.upsert_with(b"users", next);
      assert_eq!(trie.get(b"users"), Some(&Box::new(2)));
      assert_eq!(trie.try_upsert_with(b"users", next), Ok(()));
      assert_eq!(trie.get(b"users"), Some(&Box::new(3)));

      let mut seen = None;
      let result = trie.try_upsert_with(b"users", |old| {
        seen = old;
        None
      });
      assert_eq!((result, seen), (Err(AllocError), Some(Box::new(3))));
      assert_eq!((trie.len(), trie.get(b"users")), (2, Some(&Box::new(3))));

      answer.set(Answer::Block);
      assert_eq!(trie.try_upsert_with(b"users", |_| None), Ok(()));
      assert_eq!((trie.len(), trie.get(b"users")), (1, None));
      assert_eq!(trie.get(b"users/alice/settings"), Some(&Box::new(7)));
    }};
  }

  check!(unsync);
  check!(sync);
}

/// The closure has had the value, and there is no room for the removal. No right trie could
/// be left, not even for somebody who catches the panic.
#[test]
fn a_removal_that_cannot_be_finished_ends_the_process() {
  const NAME: &str = "a_removal_that_cannot_be_finished_ends_the_process";
  const ANSWER: &str = "IRADIX_TEST_ANSWER";
  if cfg!(miri) {
    // It cannot start a process.
    return;
  }

  if let Ok(name) = std::env::var(ANSWER) {
    // This is the process that ends.
    let answer = Cell::new(Answer::Block);
    let arena = Arena(&answer);
    let mut trie = unsync::Radix::<u8, Box<usize>, _>::new_in(&arena);
    trie.insert(b"users", Box::new(1));
    trie.insert(b"users/alice/settings", Box::new(7));
    answer.set(if name == "error" {
      Answer::Error
    } else {
      Answer::Panic
    });
    let edit = AssertUnwindSafe(|| trie.upsert_with(b"users", |_| None));
    let _ = catch_unwind(edit);
    return;
  }

  for name in ["error", "panic"] {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
      .args([NAME, "--exact"])
      .env(ANSWER, name)
      .output()
      .unwrap();
    // It has not come to the end of this test, and the test has not failed there.
    let code = child.status.code();
    assert!(!matches!(code, Some(0 | 101)), "{name}: {child:?}");
  }
}

/// Drop-counted value used to verify that `try_insert` and `try_upsert_with` drop
/// unstored values on `Err(AllocError)` without leaking.
#[derive(Debug, PartialEq, Eq)]
struct TrackedVal<'a>(u32, &'a Cell<usize>);

impl<'a> TrackedVal<'a> {
  fn new(v: u32, live: &'a Cell<usize>) -> Self {
    live.set(live.get() + 1);
    Self(v, live)
  }
}

impl Clone for TrackedVal<'_> {
  fn clone(&self) -> Self {
    Self::new(self.0, self.1)
  }
}

impl Drop for TrackedVal<'_> {
  fn drop(&mut self) {
    self.1.set(self.1.get() - 1);
  }
}

macro_rules! check_try_mutators {
  ($radix:ident) => {{
    let left = Cell::new(0usize);
    let full = Full(&left);
    let live = Cell::new(0usize);

    // 1. Positive (Ok) smoke check for every `try_*` method.
    {
      let mut t = $radix::<u8, TrackedVal<'_>, _>::new_in(&full);
      assert_eq!(t.try_insert(LONG, TrackedVal::new(1, &live)), Ok(None));
      assert_eq!(t.try_insert(SIBLING, TrackedVal::new(2, &live)), Ok(None));
      assert_eq!(
        t.try_insert(b"xy".as_slice(), TrackedVal::new(3, &live)),
        Ok(None)
      );
      assert_eq!(
        t.try_insert(b"xyc".as_slice(), TrackedVal::new(4, &live)),
        Ok(None)
      );
      assert_eq!(
        t.try_insert(b"xyd".as_slice(), TrackedVal::new(5, &live)),
        Ok(None)
      );
      assert_eq!(
        t.try_upsert_with(b"xy".as_slice(), |old| {
          assert_eq!(old.as_ref().map(|v| v.0), Some(3));
          Some(TrackedVal::new(30, &live))
        }),
        Ok(())
      );
      assert_eq!(t.try_delete_exact(b"xyd".as_slice()), Ok(true));
      assert_eq!(t.try_delete_exact(b"missing".as_slice()), Ok(false));
      assert_eq!(
        t.try_remove(b"xyc".as_slice()).map(|o| o.map(|v| v.0)),
        Ok(Some(4))
      );
      assert_eq!(
        t.try_insert(b"xy/1".as_slice(), TrackedVal::new(6, &live)),
        Ok(None)
      );
      assert_eq!(
        t.try_insert(b"xy/2".as_slice(), TrackedVal::new(7, &live)),
        Ok(None)
      );
      assert_eq!(
        t.try_drain_descendants(b"xy".as_slice())
          .map(|v| v.iter().map(|x| x.0).collect::<Vec<_>>()),
        Ok(vec![6, 7])
      );
      assert_eq!(
        t.try_insert(b"xy/3".as_slice(), TrackedVal::new(8, &live)),
        Ok(None)
      );
      assert_eq!(t.try_remove_descendants(b"xy".as_slice()), Ok(1));
      assert_eq!(t.try_delete_prefix(b"xy".as_slice()), Ok(1));
      let drained = t.try_drain_prefix(b"abc".as_slice()).unwrap();
      assert_eq!(drained.iter().map(|x| x.0).collect::<Vec<_>>(), vec![1, 2]);
      assert!(t.is_empty());
      drop(drained);
      drop(t);
      assert_eq!(live.get(), 0);
    }

    // 2. Step-by-step `AllocError` injection across all 8 `try_*` methods on a shared
    // trie with long labels (> 16 bytes) and wide nodes (> 16 edges).
    for op in 0..10 {
      for at in 1.. {
        left.set(0);
        let mut t = $radix::<u8, TrackedVal<'_>, _>::new_in(&full);
        t.try_insert(&LONG[..12], TrackedVal::new(1, &live))
          .unwrap();
        t.try_insert(LONG, TrackedVal::new(2, &live)).unwrap();
        t.try_insert(SIBLING, TrackedVal::new(3, &live)).unwrap();
        for i in 0u8..17 {
          t.try_insert(&[i], TrackedVal::new(10 + u32::from(i), &live))
            .unwrap();
        }
        let snap = t.clone();
        let before: Vec<(Vec<u8>, u32)> = t.iter().map(|(k, v)| (k, v.0)).collect();
        let before_live = live.get();

        left.set(at);
        let res: Result<(), AllocError> = match op {
          // try_insert: new long key on shared wide node
          0 => t
            .try_insert(
              b"zzzzzzzzzzzzzzzzzzzzzz".as_slice(),
              TrackedVal::new(99, &live),
            )
            .map(|_| ()),
          // try_remove: shared node + joining two long labels
          1 => t.try_remove(&LONG[..12]).map(|_| ()),
          // try_delete_exact: shared node + joining two long labels
          2 => t.try_delete_exact(&LONG[..12]).map(|_| ()),
          // try_upsert_with None -> Some on shared node
          3 => t.try_upsert_with(b"yyyyyyyyyyyyyyyyyyyyyy".as_slice(), |_| {
            Some(TrackedVal::new(88, &live))
          }),
          // try_upsert_with Some -> Some on shared node
          4 => t.try_upsert_with(LONG, |old| {
            assert_eq!(old.as_ref().map(|v| v.0), Some(2));
            Some(TrackedVal::new(22, &live))
          }),
          // try_upsert_with Some -> None on shared node
          5 => t.try_upsert_with(&LONG[..12], |_| None),
          // try_remove_descendants on shared node
          6 => t.try_remove_descendants(&LONG[..12]).map(|_| ()),
          // try_drain_descendants on shared node
          7 => t.try_drain_descendants(&LONG[..12]).map(|_| ()),
          // try_delete_prefix on shared node
          8 => t.try_delete_prefix(&LONG[..12]).map(|_| ()),
          // try_drain_prefix on shared node
          _ => t.try_drain_prefix(&LONG[..12]).map(|_| ()),
        };
        let failed = left.replace(0) == 0;

        // Snapshot MUST be untouched whether the op succeeded or failed.
        assert!(
          snap
            .iter()
            .map(|(k, v)| (k, v.0))
            .eq(before.iter().cloned())
        );
        match res {
          Err(AllocError) => {
            assert!(failed);
            assert!(t.iter().map(|(k, v)| (k, v.0)).eq(before.iter().cloned()));
            assert_eq!(live.get(), before_live);
          }
          Ok(()) => {
            assert!(!failed);
          }
        }
        drop((t, snap));
        assert_eq!(live.get(), 0);
        if !failed {
          assert!(at > 1, "op {op} should allocate at least once");
          break;
        }
      }
    }

    // 3. `Path::push` spill (> 16 shared levels) and `SmallStack::push` spill (> 16
    // branching levels in `values_below`) returning `Err(AllocError)` cleanly.
    let depth = 20usize;
    let mut deep = $radix::<u8, u64, _>::new_in(&full);
    let mut prefix = Vec::with_capacity(depth + 1);
    for d in 0..depth {
      prefix.push(0u8);
      deep.try_insert(&prefix, d as u64).unwrap();
      let mut branch = prefix.clone();
      branch.push(1u8);
      deep.try_insert(&branch, 100 + d as u64).unwrap();
    }
    deep.try_insert(b"\x02".as_slice(), 9999).unwrap();
    let deep_snap = deep.clone();
    let deep_before: Vec<(Vec<u8>, u64)> = deep.iter().map(|(k, &v)| (k, v)).collect();

    // Failing at allocation #1 on a deep shared key hits `Path::push` spill (level 17).
    left.set(1);
    let mut deep_key = vec![0u8; depth];
    deep_key.push(2u8);
    assert_eq!(deep.try_insert(&deep_key, 999), Err(AllocError));
    left.set(0);
    assert!(
      deep
        .iter()
        .map(|(k, &v)| (k, v))
        .eq(deep_before.iter().cloned())
    );
    assert!(
      deep_snap
        .iter()
        .map(|(k, &v)| (k, v))
        .eq(deep_before.iter().cloned())
    );

    // Failing at allocation #1 on bushy `try_delete_prefix` / `try_drain_descendants`
    // hits `SmallStack::push` spill (17th branching level in `values_below`).
    for at in 1..=3 {
      left.set(at);
      let res = deep.try_delete_prefix(b"\x00".as_slice());
      left.set(0);
      if res.is_err() {
        assert!(
          deep
            .iter()
            .map(|(k, &v)| (k, v))
            .eq(deep_before.iter().cloned())
        );
        assert!(
          deep_snap
            .iter()
            .map(|(k, &v)| (k, v))
            .eq(deep_before.iter().cloned())
        );
      } else {
        break;
      }
    }
    drop((deep, deep_snap));
  }};
}

#[test]
fn all_try_mutators_preserve_trie_and_snapshots_on_alloc_error() {
  use iradix::{sync::Radix as SyncRadix, unsync::Radix as UnsyncRadix};

  check_try_mutators!(UnsyncRadix);
  check_try_mutators!(SyncRadix);

  // Also verify `sync::Txn` forwards every `try_*` method cleanly on OOM.
  let left = Cell::new(0usize);
  let full = Full(&left);
  let mut base = SyncRadix::<u8, u64, _>::new_in(&full);
  base.try_insert(LONG, 1).unwrap();
  base.try_insert(SIBLING, 2).unwrap();
  base.try_insert(b"z".as_slice(), 3).unwrap();
  let mut txn = base.txn();
  left.set(1);
  assert_eq!(txn.try_insert(b"x".as_slice(), 4), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_remove(LONG), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_delete_exact(LONG), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_upsert_with(LONG, |_| Some(9)), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_remove_descendants(b"a".as_slice()), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_drain_descendants(b"a".as_slice()), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_delete_prefix(LONG), Err(AllocError));
  left.set(1);
  assert_eq!(txn.try_drain_prefix(LONG), Err(AllocError));
  left.set(0);
  let committed = txn.commit();
  assert_eq!(committed.len(), 3);
  assert_eq!(committed.get(LONG), Some(&1));
  assert_eq!(base.get(LONG), Some(&1));
}

#[test]
fn scan_prefix_upper_bounds_and_scratch_reuse_contracts() {
  // 1. `scan_prefix` under `Full` allocator: plain-value edge (`Target::Value`) hit +
  // multi-level `Target::Node` hit, alternating `try_next` and `try_next_back`.
  let mut single_plain = unsync::Radix::<u8, u64>::new();
  single_plain.insert(b"abcdefgh", 42);
  for at in 1.. {
    let left = Cell::new(at);
    let mut scratch = Scratch::new_in(Full(&left));
    let mut failures = 0usize;
    let mut scan = match single_plain.scan_prefix(b"abc", &mut scratch) {
      Ok(s) => s,
      Err(AllocError) => {
        failures += 1;
        single_plain.scan_prefix(b"abc", &mut scratch).unwrap()
      }
    };
    loop {
      match scan.try_next_back() {
        Ok(entry) => {
          assert_eq!(entry, Some((b"abcdefgh".as_slice(), &42)));
          break;
        }
        Err(AllocError) => failures += 1,
      }
    }
    assert_eq!(scan.try_next(), Ok(None));
    assert_eq!(scan.try_next_back(), Ok(None));
    if failures == 0 {
      assert!(at > 1);
      break;
    }
  }

  let mut trie = unsync::Radix::<u8, usize>::new();
  let key: Vec<u8> = (0..26).collect();
  for len in 0..=key.len() {
    trie.insert(&key[..len], len);
  }
  for at in 1.. {
    let left = Cell::new(at);
    let mut scratch = Scratch::new_in(Full(&left));
    let mut failures = 0usize;
    let mut scan = match trie.scan_prefix(&key[..10], &mut scratch) {
      Ok(s) => s,
      Err(AllocError) => {
        failures += 1;
        trie.scan_prefix(&key[..10], &mut scratch).unwrap()
      }
    };
    let mut expected = 10..=key.len();
    while !expected.is_empty() {
      match scan.try_next() {
        Ok(entry) => {
          let len = expected.next().unwrap();
          assert_eq!(entry, Some((&key[..len], &len)));
        }
        Err(AllocError) => failures += 1,
      }
      match scan.try_next_back() {
        Ok(entry) => {
          let len = expected.next_back();
          assert_eq!(entry.map(|(k, &v)| (k.len(), v)), len.map(|len| (len, len)));
        }
        Err(AllocError) => failures += 1,
      }
    }
    assert_eq!(scan.try_next(), Ok(None));
    if failures == 0 {
      assert!(at > 4);
      break;
    }
  }

  // 2. Bounded upper-bound `scan` failing inside `back.put_at` under `Full`.
  for at in 1.. {
    let left = Cell::new(at);
    let mut scratch = Scratch::new_in(Full(&left));
    let bounds = (Included(&key[..8]), Excluded(&key[..22]));
    let mut failures = 0usize;
    let mut scan = match trie.scan::<[u8], _, _>(bounds, &mut scratch) {
      Ok(s) => s,
      Err(AllocError) => {
        failures += 1;
        trie.scan::<[u8], _, _>(bounds, &mut scratch).unwrap()
      }
    };
    let mut got = Vec::new();
    loop {
      match scan.try_next_back() {
        Ok(Some((k, &v))) => got.push((k.len(), v)),
        Ok(None) => break,
        Err(AllocError) => failures += 1,
      }
    }
    let want: Vec<(usize, usize)> = (8..22).rev().map(|n| (n, n)).collect();
    assert_eq!(got, want);
    if failures == 0 {
      assert!(at > 4);
      break;
    }
  }

  // 3. Reuse ONE `Scratch<u8, CountingAlloc>` across different value types (`u64`,
  // `String`, `[u64; 5]`) and across `sync::Radix` and `unsync::Radix` (`room::reuse`).
  let mem = CountingAlloc::default();
  let mut scratch = Scratch::<u8, _>::new_in(mem.clone());
  let mut t_u64 = sync::Radix::<u8, u64>::new();
  let mut t_str = unsync::Radix::<u8, String>::new();
  let mut t_big = sync::Radix::<u8, [u64; 5]>::new();
  for i in 0u8..12 {
    let k = [b'k', i, i.wrapping_add(1)];
    t_u64.insert(&k, u64::from(i));
    t_str.insert(&k, format!("v{i}"));
    t_big.insert(&k, [u64::from(i); 5]);
  }
  for round in 0..3 {
    let calls_before = mem.counts.alloc_calls.load(Relaxed);
    {
      let mut s = t_u64.scan::<[u8], _, _>(.., &mut scratch).unwrap();
      let mut n = 0usize;
      while let Some((k, &v)) = s.try_next().unwrap() {
        assert_eq!(k, &[b'k', n as u8, (n as u8).wrapping_add(1)]);
        assert_eq!(v, n as u64);
        n += 1;
      }
      assert_eq!(n, 12);
    }
    {
      let mut s = t_str.scan::<[u8], _, _>(.., &mut scratch).unwrap();
      let mut n = 12usize;
      while let Some((_, v)) = s.try_next_back().unwrap() {
        n -= 1;
        assert_eq!(v, &format!("v{n}"));
      }
      assert_eq!(n, 0);
    }
    {
      let mut s = t_big.scan_prefix(b"k", &mut scratch).unwrap();
      assert_eq!(s.try_next().unwrap().unwrap().1, &[0u64; 5]);
      assert_eq!(s.try_next_back().unwrap().unwrap().1, &[11u64; 5]);
    }
    if round > 0 {
      assert_eq!(mem.counts.alloc_calls.load(Relaxed), calls_before);
    }
  }
  drop(scratch);
  mem.assert_empty();

  // 4. `Scratch` with `C: Drop` (`String`) and `C = Utf8` (split inside multi-byte char).
  let drop_mem = CountingAlloc::default();
  let mut drop_scratch = Scratch::<String, _>::new_in(drop_mem.clone());
  let mut seg = unsync::Radix::<String, u32>::new();
  seg.insert(BorrowedKey::new(&["a", "b", "c"]), 1);
  seg.insert(BorrowedKey::new(&["a", "b", "d"]), 2);
  seg.insert(BorrowedKey::new(&["a", "e"]), 3);
  for _ in 0..2 {
    let mut s = seg
      .scan_prefix(BorrowedKey::new(&["a"]), &mut drop_scratch)
      .unwrap();
    let mut got = Vec::new();
    while let Some((k, &v)) = s.try_next().unwrap() {
      got.push((k.to_vec(), v));
    }
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].1, 1);
    assert_eq!(got[2].1, 3);
  }
  drop(drop_scratch);
  drop_mem.assert_empty();

  let utf8_mem = CountingAlloc::default();
  let mut utf8_scratch = Scratch::<Utf8, _>::new_in(utf8_mem.clone());
  let mut text = unsync::Radix::<Utf8, u32>::new();
  for (k, v) in [("a", 1), ("aè", 2), ("aé", 3), ("漢", 4), ("漢字", 5)] {
    text.insert(k, v);
  }
  {
    let mut s = text.scan_prefix("a", &mut utf8_scratch).unwrap();
    assert_eq!(s.try_next().unwrap(), Some(("a", &1)));
    assert_eq!(s.try_next_back().unwrap(), Some(("aé", &3)));
    assert_eq!(s.try_next().unwrap(), Some(("aè", &2)));
    assert_eq!(s.try_next().unwrap(), None);
  }
  drop(utf8_scratch);
  utf8_mem.assert_empty();

  // 5. `Scratch` stays usable after `mem::forget(scan)` and after a panicking `Ord`.
  let mut forget_scratch = Scratch::<u8>::new();
  let scan = trie.scan::<[u8], _, _>(.., &mut forget_scratch).unwrap();
  core::mem::forget(scan);
  let mut scan = trie.scan::<[u8], _, _>(.., &mut forget_scratch).unwrap();
  assert_eq!(scan.try_next().unwrap(), Some((b"".as_slice(), &0)));
  drop(scan);

  let panic_mem = CountingAlloc::default();
  let mut panic_scratch = Scratch::<Component, _>::new_in(panic_mem.clone());
  let mut cmp_trie = unsync::Radix::<Component, u32>::new();
  cmp_trie.insert(&[Component(1), Component(2)], 1);
  cmp_trie.insert(&[Component(3), Component(4)], 2);
  // Warm up `panic_scratch` so memory is populated before the panicking scan takes it.
  {
    let mut warm = cmp_trie
      .scan::<[Component], _, _>(.., &mut panic_scratch)
      .unwrap();
    assert_eq!(warm.try_next().unwrap().unwrap().1, &1);
  }
  let bad = [Component(99)];
  expect_panic(|| {
    let _ =
      cmp_trie.scan::<[Component], _, _>((Included(bad.as_slice()), Unbounded), &mut panic_scratch);
  });
  {
    let mut scan = cmp_trie
      .scan::<[Component], _, _>(.., &mut panic_scratch)
      .unwrap();
    assert_eq!(scan.try_next().unwrap().unwrap().1, &1);
    assert_eq!(scan.try_next_back().unwrap().unwrap().1, &2);
    assert_eq!(scan.try_next().unwrap(), None);
  }
  drop(panic_scratch);
  panic_mem.assert_empty();
}

#[test]
fn shares_prefix_ptr_eq_and_first_last_value_allocate_nothing() {
  let alloc = CountingAlloc::default();

  // Empty, root-only, single-leaf, and populated tries on both faces.
  let empty_u = unsync::Radix::<u8, u64, _>::new_in(alloc.clone());
  let empty_s = sync::Radix::<u8, u64, _>::new_in(alloc.clone());
  let mut u = unsync::Radix::<u8, u64, _>::new_in(alloc.clone());
  u.insert(b"a/1", 1);
  u.insert(b"a/2", 2);
  u.insert(b"b/1", 3);
  let u_snap = u.clone();
  u.insert(b"a/3", 4);

  let mut s_root = sync::Radix::<u8, String, _>::new_in(alloc.clone());
  s_root.insert(b"", String::from("root"));
  let s_root_snap = s_root.clone();

  let mut s = sync::Radix::<u8, String, _>::new_in(alloc.clone());
  s.insert(b"a/1", String::from("v1"));
  s.insert(b"b/1", String::from("v2"));
  let s_snap = s.clone();
  s.insert(b"a/2", String::from("v3"));

  let calls = alloc.counts.alloc_calls.load(Relaxed);
  assert_zero_global_allocs(|| {
    assert_eq!((empty_u.first_value(), empty_u.last_value()), (None, None));
    assert_eq!((empty_s.first_value(), empty_s.last_value()), (None, None));
    assert_eq!(
      (
        s_root.first_value().map(String::as_str),
        s_root.last_value().map(String::as_str),
      ),
      (Some("root"), Some("root"))
    );
    assert_eq!((u.first_value(), u.last_value()), (Some(&1), Some(&3)));
    assert_eq!(
      (
        s.first_value().map(String::as_str),
        s.last_value().map(String::as_str),
      ),
      (Some("v1"), Some("v2"))
    );

    assert!(empty_u.ptr_eq(&empty_u));
    assert!(s_root.ptr_eq(&s_root_snap));
    assert!(!u.ptr_eq(&u_snap));
    assert!(!s.ptr_eq(&s_snap));

    assert!(u.shares_prefix(&u_snap, b"b/"));
    assert!(!u.shares_prefix(&u_snap, b"a/"));
    assert!(u.shares_prefix(&u_snap, b"a/1"));
    assert!(s.shares_prefix(&s_snap, b"b/"));
    assert!(!s.shares_prefix(&s_snap, b"a/"));
    assert!(s.shares_prefix(&s_snap, b"a/1"));
  });
  assert_eq!(alloc.counts.alloc_calls.load(Relaxed), calls);

  // `for_each_changed` with a distinct mark allocator (`&NoCloneAlloc`) asks nothing of `alloc`.
  let mut marks = sync::Radix::<u8, &str, _>::new_in(&NoCloneAlloc);
  marks.insert(b"a/", "a");
  marks.insert(b"b/", "b");
  let mut hit = Vec::new();
  s.for_each_changed(&s_snap, &marks, |m| hit.push(*m));
  assert_eq!(hit, ["a"]);
  assert_eq!(alloc.counts.alloc_calls.load(Relaxed), calls);

  drop((
    empty_u,
    empty_s,
    u,
    u_snap,
    s_root,
    s_root_snap,
    s,
    s_snap,
    marks,
  ));
  alloc.assert_empty();
}
