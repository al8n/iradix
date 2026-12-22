use core::{
  alloc::{AllocError, Allocator, GlobalAlloc, Layout},
  cell::Cell,
  cmp::Ordering,
  marker::PhantomData,
  ops::Bound::{Excluded, Included},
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

use iradix::{BorrowedKey, sync, unsync};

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
    assert!($t.values().copied().eq([1, 2, 3, 5, 4]));
    assert!($t.ancestors(b"abcd").copied().eq([1, 2, 3]));
    assert!($t.descendants(b"ab").copied().eq([3, 5, 4]));
    assert!($t.descendants_inclusive(b"abc").copied().eq([3, 5]));
    assert!($t.walk_path(LONG).map(|(_, v)| *v).eq([1, 2, 3, 5]));
    assert!($t.walk_prefix(b"abc").map(|(_, v)| *v).eq([3, 5]));
    assert!($t.walk_prefix_strict(b"abc").map(|(_, v)| *v).eq([5]));
  }};
}

macro_rules! check_snapshot {
  ($tree:ident, $alloc:ident) => {{
    $alloc.assert_same($tree.allocator());
    assert_eq!($tree.get(b"ab"), Some(&2));
    assert!($tree.contains(LONG));
    assert_eq!($tree.get_ancestor(b"abcx"), Some(&3));
    assert_eq!($tree.strict_ancestor(b"abc"), Some(&2));
    assert!($tree.has_ancestor(b"ax"));
    let (first, val) = $tree.minimum().unwrap();
    $alloc.assert_same(first.allocator());
    assert_eq!((first.as_slice(), *val), (b"a".as_slice(), 1));
    let (last, val) = $tree.maximum().unwrap();
    assert_eq!((last.as_slice(), *val), (b"abd".as_slice(), 4));
    assert!($tree.values().copied().eq([1, 2, 3, 5, 4]));
    assert!($tree.values_rev().copied().eq([4, 5, 3, 2, 1]));
    assert!($tree.ancestors(LONG).copied().eq([1, 2, 3, 5]));
    assert!($tree.descendants(b"ab").copied().eq([3, 5, 4]));
    assert!($tree.descendants_rev(b"ab").copied().eq([4, 5, 3]));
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
        .range_rev::<[u8], _>(bounds)
        .map(|(_, v)| *v)
        .eq([5, 3, 2])
    );
    assert!($tree.seek_lower_bound(LONG).map(|(_, v)| *v).eq([5, 4]));
    assert!(
      $tree
        .seek_reverse_lower_bound(LONG)
        .map(|(_, v)| *v)
        .eq([5, 3, 2, 1])
    );
    assert!($tree.walk_prefix(b"ab").map(|(_, v)| *v).eq([2, 3, 5, 4]));
    assert!(
      $tree
        .walk_prefix_rev(b"ab")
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
        .walk_prefix_strict_rev(b"ab")
        .map(|(_, v)| *v)
        .eq([4, 5, 3])
    );
    assert!($tree.walk_prefix(b"abcd").map(|(_, v)| *v).eq([5]));
    assert!($tree.walk_path(LONG).map(|(_, v)| *v).eq([1, 2, 3, 5]));
    assert!($tree.walk_path_rev(LONG).map(|(_, v)| *v).eq([5, 3, 2, 1]));
    let (key, value): (Vec<u8, CountingAlloc>, _) = $tree.seek_lower_bound(LONG).next().unwrap();
    $alloc.assert_same(key.allocator());
    assert_eq!($tree.get(&key), Some(value));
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
fn local_trie_uses_only_its_allocator() {
  let alloc = CountingAlloc::default();
  assert_zero_global_allocs(|| {
    let mut trie = unsync::Radix::<u8, u32, _>::new_in(alloc.clone());
    assert_eq!(trie.walk_prefix(b"x").count(), 0);
    populate!(trie, alloc);
    let snapshot = trie.clone();
    let key = check_snapshot!(snapshot, alloc);
    prune!(trie, key, alloc);
    assert_eq!(snapshot.get(LONG), Some(&5));
    trie.insert(LONG, 1);
    trie.clear();
  });
  alloc.assert_empty();
}

#[test]
fn snapshots_and_publication_use_only_their_allocator() {
  let alloc = CountingAlloc::default();
  assert_zero_global_allocs(|| {
    let empty = sync::Radix::<u8, u32, _>::new_in(alloc.clone());
    assert_eq!(empty.walk_path(b"x").count(), 0);
    let mut txn = empty.txn();
    populate!(txn, alloc);
    let base = txn.commit();
    #[cfg(feature = "watch")]
    base.notify_changes_since(&empty);

    let snapshot = base.clone();
    let key = check_snapshot!(snapshot, alloc);
    let mut txn = base.txn();
    txn.upsert_with(b"ab", |v| v.map(|v| v + 1));
    txn.insert(SIBLING, 6);
    let next = txn.commit();
    #[cfg(feature = "watch")]
    next.publish_to(&base, || true);
    assert_eq!(base.get(b"ab"), Some(&2));
    assert_eq!(next.get(b"ab"), Some(&3));

    let mut txn = next.txn();
    txn.clear();
    let cleared = txn.commit();
    #[cfg(feature = "watch")]
    cleared.notify_changes_since(&next);
    assert!(cleared.is_empty());
    let mut txn = snapshot.txn();
    prune!(txn, key, alloc);
    assert!(txn.commit().is_empty());
    assert_eq!(snapshot.get(LONG), Some(&5));
  });
  alloc.assert_empty();
}

#[test]
fn allocator_and_returned_buffers_survive_cross_thread_release() {
  let alloc = CountingAlloc::default();
  let mut txn = sync::Radix::new_in(alloc.clone()).txn();
  txn.insert(LONG, 7u32);
  let tree = txn.commit();
  let snapshot = tree.clone();

  let key = std::thread::scope(|scope| {
    let reader = scope.spawn(move || {
      let (key, value) = snapshot.minimum().unwrap();
      assert_eq!(*value, 7);
      key
    });
    let mut writer = tree.txn();
    writer.insert(LONG, 8);
    drop(tree);
    let drained = writer.drain_prefix(b"");
    drop(writer);
    assert_eq!(drained.as_slice(), &[8]);
    reader.join().unwrap()
  });
  alloc.assert_same(key.allocator());
  assert_eq!(key.as_slice(), LONG);
  assert_eq!(alloc.counts.live_allocs.load(Relaxed), 1);
  drop(key);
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

    let mut rev = $tree.seek_reverse_lower_bound($deepest.as_slice());
    assert_eq!(rev.next().unwrap().0.as_slice(), $deepest.as_slice());
    assert_eq!(rev.next().unwrap().0.as_slice(), prev);
    drop(rev);

    let mut rev_excl = $tree.range_rev::<[u8], _>((Included(prev), Excluded($deepest.as_slice())));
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

  if cfg!(miri) || std::env::var_os("IRADIX_SANITIZER").is_some() {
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

// Opening the transaction on an empty snapshot keeps all inserted nodes unique.
macro_rules! for_both_tries {
  (|$tree:ident, $alloc:ident| $body:block) => {{
    let $alloc = PanicCloneAlloc::default();
    {
      let mut $tree = unsync::Radix::<u8, u8, _>::new_in($alloc.clone());
      $body
    }
    $alloc.assert_empty();

    let $alloc = PanicCloneAlloc::default();
    {
      let mut $tree = sync::Radix::<u8, u8, _>::new_in($alloc.clone()).txn();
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
  Unwind,
}

const REMOVALS: [Removal; 4] = [
  Removal::DeleteExact,
  Removal::Remove,
  Removal::Upsert,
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
      Removal::Unwind => expect_panic(|| $tree.upsert_with($key, |_| panic!("callback"))),
    }
  };
}

#[test]
fn wide_removal_releases_index_without_cloning_allocator() {
  for method in REMOVALS {
    for_both_tries!(|tree, alloc| {
      for i in 0..9 {
        tree.insert(&[i], i);
      }
      let live = alloc.live_allocs();
      let calls = alloc.alloc_calls();
      alloc.fail_clone.store(true, Relaxed);
      remove_entry!(tree, method, &[4], 4);
      assert_eq!(tree.len(), 8);
      assert_eq!(alloc.live_allocs(), live - 2); // leaf and packed index
      assert_eq!(alloc.alloc_calls(), calls);
      for i in 0..9 {
        assert_eq!(tree.get(&[i]), (i != 4).then_some(&i));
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
      tree.insert(&[b'p', i], i);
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
    assert_eq!(alloc.live_allocs(), live - 10); // nine leaves and packed index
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

#[test]
fn exact_lookup_matches_each_component_once_on_a_single_path() {
  struct CellKey([(u8, Cell<usize>); 4]);

  impl iradix::RadixKey for CellKey {
    type Owned = u8;
    type Component<'a> = &'a (u8, Cell<usize>);
    type Iter<'a> = core::slice::Iter<'a, (u8, Cell<usize>)>;

    fn components(&self) -> Self::Iter<'_> {
      self.0.iter()
    }

    fn to_owned(c: Self::Component<'_>) -> u8 {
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
    let mut local = unsync::Radix::<char, u32, _>::new_in(tree_alloc.clone());
    local.insert(&k1, 1);
    local.insert(&k2, 2);
    assert_eq!(local.get(&k1), Some(&1));
    assert_eq!(local.get("alpha"), Some(&1));
    assert_eq!(local.get_ancestor(&k2), Some(&2));
    assert_eq!(local.remove(&k1), Some(1));

    let mut txn = sync::Radix::<char, u32, _>::new_in(tree_alloc.clone()).txn();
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

  // Value-only prefix and ancestor walks allocate traversal buffers only in `alloc`
  // and allocate 0 owned `String`/`Box<str>` components on the global allocator.
  assert_zero_global_allocs(|| {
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
        .descendants_rev(BorrowedKey::new(&["api", "v1"]))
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
        .descendants_rev(BorrowedKey::new(&["api", "v1"]))
        .copied()
        .eq([20, 30])
    );
    assert!(
      shared
        .ancestors(BorrowedKey::new(&["api", "v1", "users"]))
        .copied()
        .eq([10, 20])
    );
  });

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
  }};
}

#[test]
fn borrowed_reads_do_not_require_clone() {
  const LOCAL: unsync::Radix<u8, u32, NoCloneAlloc> = unsync::Radix::new_in(NoCloneAlloc);
  let mut local = LOCAL;
  check_borrowed_reads!(local);
  local.clear();

  fn read_shared(tree: &sync::Radix<u8, u32, NoCloneAlloc>) {
    check_borrowed_reads!(tree);
    #[cfg(feature = "watch")]
    {
      drop(tree.watch(b"key"));
      drop(tree.watch_prefix(b"key"));
      drop(tree.get_watch(b"key"));
      tree.notify_changes_since(tree);
      tree.publish_to(tree, || false);
    }
  }

  // Opening a transaction always clones A. Type-check its nonallocating
  // methods independently of construction.
  let _check_txn = |mut txn: sync::Txn<u8, u32, NoCloneAlloc>| {
    check_borrowed_reads!(txn);
    txn.clear();
    #[cfg(not(feature = "watch"))]
    read_shared(&txn.commit());
  };

  #[cfg(not(feature = "watch"))]
  {
    const TREE: sync::Radix<u8, u32, NoCloneAlloc> = sync::Radix::new_in(NoCloneAlloc);
    read_shared(&TREE);
  }
  #[cfg(feature = "watch")]
  let _check_watch = read_shared;

  // Verify `Ancestors` / `PathEntries` / `Values` / `RevValues` supertraits
  // compile with a non-cloneable allocator (`NoCloneAlloc`).
  let _check_non_clone_alloc_iters =
    |v: unsync::Values<'_, u8, u32, NoCloneAlloc>,
     rv: unsync::RevValues<'_, u8, u32, NoCloneAlloc>,
     a: unsync::Ancestors<'_, u32, NoCloneAlloc>,
     p: unsync::PathEntries<'_, u8, u32, NoCloneAlloc>| {
      fn assert_de_exact_fused<
        T: DoubleEndedIterator + ExactSizeIterator + core::iter::FusedIterator,
      >(
        _: &T,
      ) {
      }
      fn assert_exact_fused<T: ExactSizeIterator + core::iter::FusedIterator>(_: &T) {}
      fn assert_debug<T: core::fmt::Debug>(_: &T) {}

      assert_de_exact_fused(&v);
      assert_exact_fused(&rv);
      assert_de_exact_fused(&a);
      assert_debug(&a);
      assert_de_exact_fused(&p);
      assert_debug(&p);
    };
}

macro_rules! check_iterators_in_custom_alloc {
  ($tree:ident, $alloc:ident) => {{
    // Full-tree `iter`, `keys`, and `IntoIterator` use only `$alloc`.
    let mut from_for = Vec::new_in($alloc.clone());
    for (k, &v) in &$tree {
      $alloc.assert_same(k.allocator());
      from_for.push((k, v));
    }
    assert_eq!(from_for.len(), 5);

    let mut keys = $tree.keys();
    let keys_clone = keys.clone();
    let first_key = keys.next().unwrap();
    let last_key = keys.next_back().unwrap();
    $alloc.assert_same(first_key.allocator());
    $alloc.assert_same(last_key.allocator());
    assert_eq!(first_key.as_slice(), b"a");
    assert_eq!(last_key.as_slice(), b"abd");
    assert_eq!(keys.count(), 3);
    assert_eq!(keys_clone.rev().count(), 5);

    // `Values` and `RevValues` exact size, double-ended, fold/rfold, clone.
    let mut vals = $tree.values();
    assert_eq!(vals.len(), 5);
    assert_eq!(vals.next(), Some(&1));
    assert_eq!(vals.next_back(), Some(&4));
    assert_eq!(vals.len(), 3);
    let vals_clone = vals.clone();
    assert_eq!(vals.fold(0u32, |a, &v| a * 10 + v), 235);
    assert_eq!(vals_clone.rfold(0u32, |a, &v| a * 10 + v), 532);

    let mut rvals = $tree.values_rev();
    assert_eq!(rvals.len(), 5);
    assert_eq!(rvals.next(), Some(&4));
    assert_eq!(rvals.clone().count(), 4);
    assert_eq!(rvals.fold(0u32, |a, &v| a * 10 + v), 5321);

    // `Ancestors` and `PathEntries`: `as_slice`, `Clone`, `DoubleEnded`, `ExactSize`, `nth`/`nth_back`.
    let mut anc = $tree.ancestors(LONG);
    assert_eq!(anc.as_slice(), &[&1, &2, &3, &5]);
    let anc_clone = anc.clone();
    assert_eq!(anc.next(), Some(&1));
    assert_eq!(anc.next_back(), Some(&5));
    assert_eq!(anc.as_slice(), &[&2, &3]);
    assert_eq!(anc.len(), 2);
    assert_eq!(anc_clone.len(), 4);

    let mut path = $tree.walk_path(LONG);
    assert_eq!(path.len(), 4);
    assert_eq!(path.as_slice().len(), 4);
    let mut path_clone = path.clone();
    let (pk0, pv0) = path.next().unwrap();
    $alloc.assert_same(pk0.allocator());
    assert_eq!((pk0.as_slice(), *pv0), (b"a".as_slice(), 1));
    let (pkl, pvl) = path.next_back().unwrap();
    $alloc.assert_same(pkl.allocator());
    assert_eq!((pkl.as_slice(), *pvl), (LONG, 5));
    assert_eq!(path.len(), 2);
    assert_eq!(path_clone.nth(1).unwrap().1, &2);
    let zero = 0usize;
    assert_eq!(path_clone.nth_back(zero).unwrap().1, &5);
    assert_eq!(path_clone.count(), 1);

    // `Range` double-ended + `Clone`, `RevRange` + `Clone`, `Descendants`/`RevDescendants` + `Clone`.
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

    let rrng = $tree.range_rev::<[u8], _>((Included(b"ab".as_slice()), Excluded(b"abd".as_slice())));
    assert_eq!(rrng.clone().count(), 3);
    assert_eq!(rrng.fold(0u32, |a, (_, &v)| a * 10 + v), 532);

    let desc = $tree.descendants(b"ab".as_slice());
    assert_eq!(desc.clone().count(), 3);
    assert_eq!(desc.fold(0u32, |a, &v| a * 10 + v), 354);

    let rdesc = $tree.descendants_rev(b"ab".as_slice());
    assert_eq!(rdesc.clone().count(), 3);
    assert_eq!(rdesc.fold(0u32, |a, &v| a * 10 + v), 453);
  }};
}

#[test]
fn iterators_use_only_custom_allocator_and_support_supertraits() {
  let alloc = CountingAlloc::default();
  assert_zero_global_allocs(|| {
    let mut local = unsync::Radix::<u8, u32, _>::new_in(alloc.clone());
    populate!(local, alloc);
    check_iterators_in_custom_alloc!(local, alloc);

    let mut txn = sync::Radix::<u8, u32, _>::new_in(alloc.clone()).txn();
    populate!(txn, alloc);
    let shared = txn.commit();
    check_iterators_in_custom_alloc!(shared, alloc);
  });
  alloc.assert_empty();
}

#[cfg(feature = "watch")]
mod publication {
  use super::*;
  use core::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
  };

  fn poll(changed: &mut sync::Changed) -> Poll<()> {
    Future::poll(Pin::new(changed), &mut Context::from_waker(Waker::noop()))
  }

  #[test]
  fn empty_transitions_need_no_allocator_clone_or_buffer() {
    for publish in [false, true] {
      let alloc = PanicCloneAlloc::default();
      let base = sync::Radix::new_in(alloc.clone());
      let same = base.txn().commit();
      let mut txn = base.txn();
      txn.insert(b"k", 1);
      let next = txn.commit();
      let mut changed = base.watch(b"k").changed();
      assert!(poll(&mut changed).is_pending());

      let calls = alloc.alloc_calls();
      alloc.fail_clone.store(true, Relaxed);
      let mut swapped = false;
      same.publish_to(&base, || {
        swapped = true;
        true
      });
      assert!(swapped);
      same.notify_changes_since(&base);
      next.publish_to(&base, || false);
      assert!(poll(&mut changed).is_pending());
      if publish {
        next.publish_to(&base, || true);
      } else {
        next.notify_changes_since(&base);
      }
      assert!(poll(&mut changed).is_ready());
      assert_eq!(alloc.alloc_calls(), calls);
      drop((changed, next, same, base));
      alloc.assert_empty();
    }
  }

  #[test]
  fn shared_root_skips_collection_but_still_attempts_swap() {
    let alloc = PanicCloneAlloc::default();
    let mut txn = sync::Radix::new_in(alloc.clone()).txn();
    txn.insert(b"k", 1);
    let base = txn.commit();
    let same = base.txn().commit();
    let mut changed = base.watch(b"k").changed();
    let calls = alloc.alloc_calls();
    alloc.fail_clone.store(true, Relaxed);
    let mut swapped = false;
    same.publish_to(&base, || {
      swapped = true;
      true
    });
    assert!(swapped);
    same.notify_changes_since(&base);
    assert!(poll(&mut changed).is_pending());
    assert_eq!(alloc.alloc_calls(), calls);
    drop((changed, same, base));
    alloc.assert_empty();
  }

  #[test]
  fn comparison_panic_during_collection_prevents_swap() {
    let mut txn = sync::Radix::new().txn();
    txn.insert(&[Component(99)], 1);
    let base = txn.commit();
    let root: &[Component] = &[];
    let mut changed = base.watch(root).changed();
    let mut txn = base.txn();
    txn.insert(root, 2);
    let next = txn.commit();

    // The root slot is collected before the diff compares its child edges.
    let mut swap_called = false;
    expect_panic(|| {
      next.publish_to(&base, || {
        swap_called = true;
        true
      });
    });
    assert!(!swap_called);
    assert!(poll(&mut changed).is_pending());
  }

  #[test]
  fn direct_notification_and_publish_borrow_allocator_without_cloning() {
    for publish in [false, true] {
      for clear in [false, true] {
        let alloc = PanicCloneAlloc::default();
        let mut txn = sync::Radix::new_in(alloc.clone()).txn();
        txn.insert(b"changed", 1);
        txn.insert(b"kept", 2);
        let base = txn.commit();
        let mut txn = base.txn();
        if clear {
          txn.clear();
        } else {
          txn.insert(b"changed", 3);
        }
        let next = txn.commit();
        let mut w_changed = base.watch(b"changed").changed();
        let mut w_kept = base.watch(b"kept").changed();
        assert!(poll(&mut w_changed).is_pending());
        assert!(poll(&mut w_kept).is_pending());

        alloc.fail_clone.store(true, Relaxed);
        if publish {
          next.publish_to(&base, || false);
          assert!(poll(&mut w_changed).is_pending());
          assert!(poll(&mut w_kept).is_pending());
          let mut swap_called = false;
          next.publish_to(&base, || {
            swap_called = true;
            true
          });
          assert!(swap_called);
        } else {
          // Simulate external publication followed by direct notification.
          next.notify_changes_since(&base);
        }
        assert!(poll(&mut w_changed).is_ready());
        if clear {
          assert!(poll(&mut w_kept).is_ready());
        } else {
          assert!(poll(&mut w_kept).is_pending());
        }
        drop((w_changed, w_kept, next, base));
        alloc.assert_empty();
      }
    }
  }
}
