use super::{
  ArcKind, Counter, Edge, Link, RcKind, Root,
  label::{LABEL_INLINE, Label},
  store::{Change, Loose},
};
use core::{
  alloc::{AllocError, Allocator, Layout},
  cell::Cell,
  ptr::NonNull,
};
use std::{
  alloc::{Global, System},
  panic::{AssertUnwindSafe, catch_unwind},
  rc::Rc,
};

mod edits;
mod failures;
#[cfg(loom)]
mod interleavings;
mod teardown;

#[derive(Default)]
struct Stats {
  allocations: Cell<usize>,
  /// From here on an allocation is an error of the test.
  sealed: Cell<bool>,
  fail_clone_at: Cell<Option<usize>>,
  deallocations: Cell<usize>,
  /// The deallocation that unwinds, after it has freed its memory.
  fail_deallocation_at: Cell<Option<usize>>,
  live: Cell<usize>,
  bytes: Cell<usize>,
  clones: Cell<usize>,
}

type BigAlloc = StatefulAlloc<8>;

struct StatefulAlloc<const N: usize> {
  stats: Rc<Stats>,
  _state: [u64; N],
}

impl<const N: usize> Default for StatefulAlloc<N> {
  fn default() -> Self {
    Self {
      stats: Rc::default(),
      _state: [0; N],
    }
  }
}

impl<const N: usize> Clone for StatefulAlloc<N> {
  fn clone(&self) -> Self {
    self.stats.clones.set(self.stats.clones.get() + 1);
    assert_ne!(
      self.stats.fail_clone_at.get(),
      Some(self.stats.clones.get()),
      "allocator clone"
    );
    Self {
      stats: self.stats.clone(),
      _state: self._state,
    }
  }
}

impl<const N: usize> StatefulAlloc<N> {
  fn assert_empty(&self) {
    assert_eq!(self.stats.live.get(), 0);
    assert_eq!(self.stats.bytes.get(), 0);
    assert_eq!(Rc::strong_count(&self.stats), 1);
  }
}

// SAFETY: All clones delegate to System with the original pointer and layout.
unsafe impl<const N: usize> Allocator for StatefulAlloc<N> {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    assert!(!self.stats.sealed.get(), "allocation");
    let block = System.allocate(layout)?;
    self.stats.allocations.set(self.stats.allocations.get() + 1);
    self.stats.live.set(self.stats.live.get() + 1);
    self.stats.bytes.set(self.stats.bytes.get() + layout.size());
    Ok(block)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: This is a live allocation returned by System above.
    unsafe { System.deallocate(ptr, layout) };
    self.stats.live.set(self.stats.live.get() - 1);
    self.stats.bytes.set(self.stats.bytes.get() - layout.size());
    self
      .stats
      .deallocations
      .set(self.stats.deallocations.get() + 1);
    assert_ne!(
      self.stats.fail_deallocation_at.get(),
      Some(self.stats.deallocations.get()),
      "deallocation"
    );
  }
}

#[test]
fn compact_ownership_and_labels() {
  let word = size_of::<usize>();
  const { assert!(size_of::<BigAlloc>() >= 64) };
  assert_eq!(size_of::<Link<ArcKind, u8, u64, BigAlloc>>(), word);
  assert_eq!(size_of::<Link<RcKind, u8, u64, BigAlloc>>(), word);
  // The inline bytes occupy four words on 32-bit targets.
  #[cfg(target_pointer_width = "64")]
  let label_bytes = 3 * word;
  #[cfg(not(target_pointer_width = "64"))]
  let label_bytes = LABEL_INLINE.max(2 * word) + word;
  assert_eq!(size_of::<Label<u8, Global>>(), label_bytes);
  assert_eq!(
    size_of::<Edge<ArcKind, u8, u64, Global>>(),
    label_bytes + word
  );
  assert_eq!(
    size_of::<Edge<RcKind, u8, u64, Global>>(),
    label_bytes + word
  );
}

/// A link to a node that has only a value.
fn owner<P: Counter, V, A: Allocator + Clone>(value: V, alloc: &A) -> Link<P, u8, V, A> {
  Link::leaf(value, alloc).unwrap()
}

fn label_of<C, A: Allocator>(items: impl IntoIterator<Item = C>, alloc: A) -> Label<C, A> {
  Label::from_iter_in(items, alloc).unwrap()
}

fn check_owners<P: Counter>() {
  let alloc = BigAlloc::default();
  let mut a = owner::<P, _, _>(11u64, &alloc);
  assert_eq!(a.strong_count(), 1);
  assert!(a.is_ours());
  let before = alloc.stats.clones.get();
  assert_eq!(a.replace_value(Some(13)), Some(11));
  assert_eq!(alloc.stats.clones.get(), before);

  let b = a.clone();
  assert_eq!(a.strong_count(), 2);
  assert!(a.ptr_eq(&b));
  assert!(!a.is_ours());
  // A shared node is never changed.
  assert!(catch_unwind(AssertUnwindSafe(|| a.replace_value(None))).is_err());
  assert_eq!(a.node().value(), Some(&13));

  let c = a.copy(Some(14), Change::None, &alloc).unwrap();
  assert_eq!((b.node().value(), c.node().value()), (Some(&13), Some(&14)));
  assert!(!a.ptr_eq(&c));
  assert_eq!((a.strong_count(), c.strong_count()), (2, 1));
  assert_eq!(alloc.stats.live.get(), 2);
  drop((a, b, c));
  alloc.assert_empty();

  let drops = Cell::new(0);
  let owner = owner::<P, _, _>(Tracked::new(0, &drops, Some(0)), &alloc);
  drop(owner.clone());
  assert_eq!(drops.get(), 0);
  assert!(catch_unwind(AssertUnwindSafe(|| drop(owner))).is_err());
  assert_eq!(drops.get(), 1);
  alloc.assert_empty();
}

#[test]
fn atomic_owners() {
  check_owners::<ArcKind>();
}

#[test]
fn local_owners() {
  check_owners::<RcKind>();
}

#[test]
fn large_allocator_unwind_releases_owner_and_heap_label() {
  type LargeAlloc = StatefulAlloc<512>;
  const { assert!(size_of::<LargeAlloc>() >= 4096) };

  fn check<P: Counter>() {
    let alloc = LargeAlloc::default();
    let drops = Cell::new(0);
    let label = label_of(
      (0..=LABEL_INLINE).map(|id| Tracked::new(id, &drops, Some(0))),
      alloc.clone(),
    );
    let owner = owner::<P, _, _>(label, &alloc);
    assert_eq!(core::mem::size_of_val(&owner), size_of::<usize>());
    assert_eq!(alloc.stats.live.get(), 2);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(owner))).is_err());
    assert_eq!(drops.get(), LABEL_INLINE + 1);
    alloc.assert_empty();
  }

  check::<ArcKind>();
  check::<RcKind>();
}

#[test]
fn the_index_follows_every_edge() {
  let alloc = BigAlloc::default();
  let edge = |c| Loose::<RcKind, _, _, _>::leaf(label_of([c], alloc.clone()), c, &alloc).unwrap();
  let mut node = Link::with_room(0, &alloc).unwrap();
  // In at both ends and in the middle, past the border of the index and back, twice.
  for _ in 0..2 {
    for (len, c) in [0u8, 200, 100, 50, 150, 25, 75, 125, 175, 12, 37, 62]
      .into_iter()
      .enumerate()
    {
      let at = node.node().search_owned(&c).unwrap_err();
      node.insert_edge(at, edge(c)).unwrap();
      assert_eq!(node.node().len(), len + 1);
      assert!(node.node().index_is_right());
      assert_eq!(node.node().search::<[u8]>(&c), Ok(at));
    }
    let wide = node.copy(None, Change::None, &alloc).unwrap();
    assert!(wide.node().index_is_right());
    for (left, c) in [100u8, 0, 200, 37, 150, 12, 62, 25, 75, 125, 175, 50]
      .into_iter()
      .enumerate()
    {
      let at = node.node().search_owned(&c).unwrap();
      drop(node.take_edge(at, &alloc));
      assert_eq!(node.node().len(), 11 - left);
      assert!(node.node().index_is_right());
      assert_eq!(node.node().search_owned(&c), Err(at));
    }
    assert_eq!(wide.node().len(), 12);
  }
  drop(node);
  alloc.assert_empty();
}

#[test]
fn last_allocator_clone_failure_preserves_root_identity_and_length() {
  type Tree = Root<RcKind, u8, u8, BigAlloc>;
  fn check(base: &Tree, edit: impl Fn(&mut Tree)) {
    let stats = &base.allocator().stats;
    let mut trial = base.clone();
    let before = stats.clones.get();
    edit(&mut trial);
    let clones = stats.clones.get() - before;
    assert!(clones > 0);
    drop(trial);

    let mut work = base.clone();
    stats.fail_clone_at.set(Some(stats.clones.get() + clones));
    assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut work))).is_err());
    stats.fail_clone_at.set(None);
    assert_eq!(work.len(), base.len());
    assert_eq!(work.count_values(), work.len());
    assert!(work.is_canonical());
    match (&base.root, &work.root) {
      (None, None) => {}
      (Some(a), Some(b)) => assert!(a.ptr_eq(b)),
      _ => panic!("root presence changed"),
    }
  }

  let alloc = BigAlloc::default();
  let mut base = Tree::new_in(alloc.clone());
  check(&base, |work| {
    work.insert::<[u8], _>(b"first".iter(), 1).unwrap();
  });
  base.insert::<[u8], _>(b"a".iter(), 1).unwrap();
  base.insert::<[u8], _>(b"abc".iter(), 2).unwrap();
  base.insert::<[u8], _>(b"abd".iter(), 3).unwrap();
  base.insert::<[u8], _>(b"xyz".iter(), 4).unwrap();
  check(&base, |work| {
    work.insert::<[u8], _>(b"abe".iter(), 5).unwrap();
  });
  check(&base, |work| {
    work
      .upsert_with::<[u8], _, _>(b"xz".iter(), |_| Some(5))
      .unwrap();
  });
  check(&base, |work| {
    work.remove_descendants::<[u8], _>(b"ab".iter()).unwrap();
  });
  check(&base, |work| {
    work.delete_prefix::<[u8], _>(b"abc".iter()).unwrap();
  });
  check(&base, |work| {
    drop(work.drain_descendants::<[u8], _>(b"ab".iter()).unwrap());
  });
  check(&base, |work| {
    drop(work.drain_prefix::<[u8], _>(b"abc".iter()).unwrap());
  });
  drop(base);
  alloc.assert_empty();
}

#[test]
fn labels_across_inline_boundary() {
  let alloc = BigAlloc::default();
  for n in 0..=64usize {
    let expected: Vec<_> = (0..n).collect();
    for label in [
      label_of(0..n, alloc.clone()),
      label_of((0..n).filter(|_| true), alloc.clone()),
      Label::from_slice_cloned_in(&expected, alloc.clone()).unwrap(),
    ] {
      assert_eq!(label.len(), n);
      assert_eq!(label.is_empty(), n == 0);
      assert_eq!(label.as_slice(), expected.as_slice());
      let cloned = label.try_clone().unwrap();
      assert_eq!(&*cloned, expected.as_slice());
      if n <= LABEL_INLINE {
        assert_eq!(alloc.stats.live.get(), 0);
      } else {
        assert!(alloc.stats.live.get() >= 2);
      }
    }
    alloc.assert_empty();
  }
}

#[test]
fn reserve_keeps_inline_storage_spills_and_grows() {
  for (len, additional) in [(8, 8), (10, 10), (20, 10)] {
    let alloc = BigAlloc::default();
    let drops = Cell::new(0);
    let parts = |range: core::ops::Range<usize>| {
      label_of(range.map(|i| Tracked::new(i, &drops, None)), alloc.clone())
    };
    let mut label = parts(0..len);
    let mut tail = parts(len..len + additional);
    let clones = alloc.stats.clones.get();
    assert_eq!(label.first_component().id, 0);
    label.reserve(additional).unwrap();
    assert_eq!(alloc.stats.clones.get(), clones);
    assert_eq!(label.len(), len);
    assert_eq!(label.first_component().id, 0);
    if len + additional <= LABEL_INLINE {
      assert_eq!(alloc.stats.allocations.get(), 0);
    } else {
      assert_eq!(alloc.stats.live.get(), 1);
      assert_eq!(
        alloc.stats.bytes.get(),
        (len + additional) * size_of::<Tracked<'_>>()
      );
    }
    label.append(&mut tail);
    assert!(label.iter().map(|item| item.id).eq(0..len + additional));
    assert_eq!(drops.get(), 0);
    drop((label, tail));
    assert_eq!(drops.get(), len + additional);
    alloc.assert_empty();
  }
}

#[test]
fn reserve_reuses_heap_capacity_and_checks_overflow() {
  let alloc = BigAlloc::default();
  let mut label = Label::with_capacity_in(32, alloc.clone()).unwrap();
  label.append(&mut label_of(1u8..=12, alloc.clone()));
  let ptr = label.as_ptr();
  let clones = alloc.stats.clones.get();
  label.reserve(20).unwrap();
  assert_eq!(alloc.stats.allocations.get(), 1);
  assert_eq!(alloc.stats.clones.get(), clones);
  assert_eq!(label.as_ptr(), ptr);
  assert_eq!(*label.first_component(), 1);
  assert!(catch_unwind(AssertUnwindSafe(|| label.reserve(usize::MAX))).is_err());
  assert!(label.iter().copied().eq(1..=12));
  drop(label);
  alloc.assert_empty();
}

#[test]
fn reserve_overflow_preserves_the_initialized_prefix() {
  let alloc = BigAlloc::default();
  for len in [LABEL_INLINE, LABEL_INLINE + 1] {
    let mut label = label_of(0..len, alloc.clone());
    let live = alloc.stats.live.get();
    // Covers both usize addition overflow and Layout::array size overflow.
    assert!(catch_unwind(AssertUnwindSafe(|| label.reserve(usize::MAX))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| label.reserve(isize::MAX as usize))).is_err());
    assert_eq!(alloc.stats.live.get(), live);
    assert!(label.iter().copied().eq(0..len));
    drop(label);
    alloc.assert_empty();
  }
}

#[test]
fn first_component_rejects_empty_labels() {
  let alloc = BigAlloc::default();
  for capacity in [0, LABEL_INLINE + 1] {
    let label = Label::<u8, _>::with_capacity_in(capacity, alloc.clone()).unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| label.first_component())).is_err());
    drop(label);
    alloc.assert_empty();
  }
}

#[test]
fn reserve_zero_sized_and_overaligned_labels() {
  #[repr(align(128))]
  struct Zst;
  #[repr(align(128))]
  struct Aligned(usize);

  let alloc = BigAlloc::default();
  let mut zst = label_of([Zst], alloc.clone());
  zst.reserve(LABEL_INLINE).unwrap();
  zst.reserve(usize::MAX - 1).unwrap();
  zst.append(&mut label_of((0..LABEL_INLINE).map(|_| Zst), alloc.clone()));
  assert_eq!(zst.len(), LABEL_INLINE + 1);
  assert_eq!(zst.as_ptr().align_offset(128), 0);
  assert_eq!(alloc.stats.allocations.get(), 0);
  drop(zst);
  alloc.assert_empty();

  let mut aligned = label_of((0..10).map(Aligned), alloc.clone());
  for start in [10, 20] {
    aligned.reserve(10).unwrap();
    assert_eq!(aligned.as_ptr().align_offset(128), 0);
    assert_eq!(aligned.first_component().0, 0);
    aligned.append(&mut label_of(
      (start..start + 10).map(Aligned),
      alloc.clone(),
    ));
    assert!(aligned.iter().map(|item| item.0).eq(0..start + 10));
  }
  drop(aligned);
  alloc.assert_empty();
}

#[test]
fn zero_sized_and_overaligned_labels() {
  #[repr(align(128))]
  #[derive(Clone)]
  struct Aligned(usize);
  let alloc = BigAlloc::default();
  for n in [0, 1, 16, 17, 33] {
    let mut zst = label_of((0..n).map(|_| ()), alloc.clone());
    let mut joined = Label::with_capacity_in(n * 2, alloc.clone()).unwrap();
    joined.append(&mut zst.try_clone().unwrap());
    joined.append(&mut zst);
    assert_eq!(joined.len(), n * 2);
    assert_eq!(alloc.stats.live.get(), 0);
    let aligned = label_of((0..n).filter(|_| true).map(Aligned), alloc.clone());
    assert_eq!(aligned.as_ptr().align_offset(128), 0);
    assert!(
      aligned
        .try_clone()
        .unwrap()
        .iter()
        .map(|item| item.0)
        .eq(0..n)
    );
  }
  alloc.assert_empty();
}

struct Tracked<'a> {
  id: usize,
  drops: &'a Cell<usize>,
  panic_on_drop: Option<usize>,
}

impl<'a> Tracked<'a> {
  fn new(id: usize, drops: &'a Cell<usize>, panic_on_drop: Option<usize>) -> Self {
    Self {
      id,
      drops,
      panic_on_drop,
    }
  }
}

impl Clone for Tracked<'_> {
  fn clone(&self) -> Self {
    assert_ne!(self.id, 3, "clone");
    Self::new(self.id, self.drops, self.panic_on_drop)
  }
}

impl Drop for Tracked<'_> {
  fn drop(&mut self) {
    self.drops.set(self.drops.get() + 1);
    assert_ne!(self.panic_on_drop, Some(self.id), "drop");
  }
}

#[test]
fn appending_moves_each_component_once() {
  let alloc = BigAlloc::default();
  for (left, right) in [(0, 0), (5, 6), (16, 1), (4, 20), (19, 5), (17, 21)] {
    let drops = Cell::new(0);
    let parts = |range: core::ops::Range<usize>| {
      label_of(range.map(|i| Tracked::new(i, &drops, None)), alloc.clone())
    };
    let mut joined = Label::with_capacity_in(left + right, alloc.clone()).unwrap();
    joined.append(&mut parts(0..left));
    joined.append(&mut parts(left..left + right));
    assert_eq!(drops.get(), 0);
    assert!(joined.iter().map(|item| item.id).eq(0..left + right));
    drop(joined);
    assert_eq!(drops.get(), left + right);
    alloc.assert_empty();
  }
}

#[test]
fn short_heap_label_can_move_back_inline() {
  let alloc = BigAlloc::default();
  let mut heap = Label::with_capacity_in(LABEL_INLINE + 1, alloc.clone()).unwrap();
  heap.append(&mut Label::from_slice_cloned_in(b"abc", alloc.clone()).unwrap());
  let mut inline = Label::new_in(alloc.clone());
  inline.append(&mut heap);
  drop(heap);
  assert_eq!(inline.as_slice(), b"abc");
  assert_eq!(alloc.stats.live.get(), 0);
  drop(inline);
  alloc.assert_empty();
}

#[test]
fn iterator_and_spill_unwind_release_initialized_prefix() {
  let alloc = BigAlloc::default();
  for (at, hide_hint) in [
    (5, true),
    (LABEL_INLINE, true),
    (LABEL_INLINE + 1, true),
    (20, true),
    (20, false),
  ] {
    let drops = Cell::new(0);
    assert!(
      catch_unwind(AssertUnwindSafe(|| {
        let items = (0..32).map(|i| {
          assert_ne!(i, at, "next");
          Tracked::new(i, &drops, None)
        });
        if hide_hint {
          label_of(items.filter(|_| true), alloc.clone())
        } else {
          label_of(items, alloc.clone())
        }
      }))
      .is_err()
    );
    assert_eq!(drops.get(), at);
    alloc.assert_empty();
  }
}

#[test]
fn clone_and_drop_unwind_release_inline_and_heap_labels() {
  let alloc = BigAlloc::default();
  for len in [8, 32] {
    let drops = Cell::new(0);
    let source: Vec<_> = (0..len).map(|i| Tracked::new(i, &drops, None)).collect();
    assert!(
      catch_unwind(AssertUnwindSafe(|| {
        Label::from_slice_cloned_in(&source, alloc.clone()).unwrap()
      }))
      .is_err()
    );
    assert_eq!(drops.get(), 3);
    alloc.assert_empty();
    drop(source);
    assert_eq!(drops.get(), len + 3);

    let drops = Cell::new(0);
    let label = label_of(
      (0..len).map(|i| Tracked::new(i, &drops, Some(3))),
      alloc.clone(),
    );
    assert!(catch_unwind(AssertUnwindSafe(|| drop(label))).is_err());
    assert_eq!(drops.get(), len);
    alloc.assert_empty();
  }
}
