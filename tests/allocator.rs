use core::{
  alloc::{AllocError, Allocator, GlobalAlloc, Layout},
  cell::Cell,
  cmp::Ordering,
  marker::PhantomData,
  ops::Bound::{Excluded, Included},
  ptr::NonNull,
  sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use std::{
  alloc::{Global, System},
  panic::{AssertUnwindSafe, catch_unwind},
  rc::Rc,
  sync::Arc,
};

use iradix::{sync, unsync};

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
}
