use super::{ArcKind, Edge, Label, NodeArc, NodePtr, NodeRc, RcKind, label::LABEL_INLINE};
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

#[derive(Default)]
struct Stats {
  live: Cell<usize>,
  bytes: Cell<usize>,
  clones: Cell<usize>,
}

#[derive(Default)]
struct BigAlloc {
  stats: Rc<Stats>,
  _state: [u64; 8],
}

impl Clone for BigAlloc {
  fn clone(&self) -> Self {
    self.stats.clones.set(self.stats.clones.get() + 1);
    Self {
      stats: self.stats.clone(),
      _state: self._state,
    }
  }
}

impl BigAlloc {
  fn assert_empty(&self) {
    assert_eq!(self.stats.live.get(), 0);
    assert_eq!(self.stats.bytes.get(), 0);
    assert_eq!(Rc::strong_count(&self.stats), 1);
  }
}

// SAFETY: All clones delegate to System with the original pointer and layout.
unsafe impl Allocator for BigAlloc {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    let block = System.allocate(layout)?;
    self.stats.live.set(self.stats.live.get() + 1);
    self.stats.bytes.set(self.stats.bytes.get() + layout.size());
    Ok(block)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: This is a live allocation returned by System above.
    unsafe { System.deallocate(ptr, layout) };
    self.stats.live.set(self.stats.live.get() - 1);
    self.stats.bytes.set(self.stats.bytes.get() - layout.size());
  }
}

#[test]
fn compact_ownership_and_labels() {
  let word = size_of::<usize>();
  const { assert!(size_of::<BigAlloc>() >= 64) };
  assert_eq!(size_of::<NodeArc<u64, BigAlloc>>(), word);
  assert_eq!(size_of::<NodeRc<u64, BigAlloc>>(), word);
  #[cfg(feature = "watch")]
  assert_eq!(size_of::<super::WatchSlot>(), word);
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

fn check_owners<P: NodePtr>() {
  let alloc = BigAlloc::default();
  let mut a = P::new_in(11u64, alloc.clone());
  assert_eq!(P::strong_count::<u64, BigAlloc>(&a), 1);
  *P::get_mut::<u64, BigAlloc>(&mut a).unwrap() = 12;
  let before = alloc.stats.clones.get();
  *P::make_mut_in::<u64, BigAlloc>(&mut a, &alloc) += 1;
  assert_eq!(alloc.stats.clones.get(), before);
  let mut b = a.clone();
  assert_eq!(P::strong_count::<u64, BigAlloc>(&a), 2);
  assert!(P::ptr_eq::<u64, BigAlloc>(&a, &b));
  assert!(P::get_mut::<u64, BigAlloc>(&mut a).is_none());
  *P::make_mut_in::<u64, BigAlloc>(&mut b, &alloc) += 1;
  assert_eq!((*a, *b), (13, 14));
  assert!(!P::ptr_eq::<u64, BigAlloc>(&a, &b));
  assert_eq!(P::strong_count::<u64, BigAlloc>(&a), 1);
  assert_eq!(P::strong_count::<u64, BigAlloc>(&b), 1);
  assert_eq!(alloc.stats.live.get(), 2);
  drop((a, b));
  alloc.assert_empty();

  struct PanicClone;
  impl Clone for PanicClone {
    fn clone(&self) -> Self {
      panic!("clone");
    }
  }
  let mut original = P::new_in(PanicClone, alloc.clone());
  P::make_mut_in::<PanicClone, BigAlloc>(&mut original, &alloc);
  let snapshot = original.clone();
  assert!(
    catch_unwind(AssertUnwindSafe(|| {
      P::make_mut_in::<PanicClone, BigAlloc>(&mut original, &alloc);
    }))
    .is_err()
  );
  assert!(P::ptr_eq::<PanicClone, BigAlloc>(&original, &snapshot));
  assert_eq!(P::strong_count::<PanicClone, BigAlloc>(&original), 2);
  drop(snapshot);
  assert!(P::get_mut::<PanicClone, BigAlloc>(&mut original).is_some());
  drop(original);
  alloc.assert_empty();

  let drops = Cell::new(0);
  let owner = P::new_in(Tracked::new(0, &drops, Some(0)), alloc.clone());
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
fn labels_across_inline_boundary() {
  let alloc = BigAlloc::default();
  for n in 0..=64usize {
    let expected: Vec<_> = (0..n).collect();
    for label in [
      Label::from_iter_in(0..n, alloc.clone()),
      Label::from_iter_in((0..n).filter(|_| true), alloc.clone()),
      Label::from_slice_cloned_in(&expected, alloc.clone()),
    ] {
      assert_eq!(label.len(), n);
      assert_eq!(label.is_empty(), n == 0);
      assert_eq!(label.as_slice(), expected.as_slice());
      let cloned = label.clone();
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
fn zero_sized_and_overaligned_labels() {
  #[repr(align(128))]
  #[derive(Clone)]
  struct Aligned(usize);
  let alloc = BigAlloc::default();
  for n in [0, 1, 16, 17, 33] {
    let zst = Label::from_iter_in((0..n).map(|_| ()), alloc.clone());
    let mut joined = Label::with_capacity_in(n * 2, alloc.clone());
    joined.append_moved(zst.clone());
    joined.append_moved(zst);
    assert_eq!(joined.len(), n * 2);
    assert_eq!(alloc.stats.live.get(), 0);
    let aligned = Label::from_iter_in((0..n).filter(|_| true).map(Aligned), alloc.clone());
    assert_eq!(aligned.as_ptr().align_offset(128), 0);
    assert!(aligned.clone().iter().map(|item| item.0).eq(0..n));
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
      Label::from_iter_in(range.map(|i| Tracked::new(i, &drops, None)), alloc.clone())
    };
    let mut joined = Label::with_capacity_in(left + right, alloc.clone());
    joined.append_moved(parts(0..left));
    joined.append_moved(parts(left..left + right));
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
  let mut heap = Label::with_capacity_in(LABEL_INLINE + 1, alloc.clone());
  heap.append_moved(Label::from_slice_cloned_in(b"abc", alloc.clone()));
  let mut inline = Label::new_in(alloc.clone());
  inline.append_moved(heap);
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
          Label::from_iter_in(items.filter(|_| true), alloc.clone())
        } else {
          Label::from_iter_in(items, alloc.clone())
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
        Label::from_slice_cloned_in(&source, alloc.clone())
      }))
      .is_err()
    );
    assert_eq!(drops.get(), 3);
    alloc.assert_empty();
    drop(source);
    assert_eq!(drops.get(), len + 3);

    let drops = Cell::new(0);
    let label = Label::from_iter_in(
      (0..len).map(|i| Tracked::new(i, &drops, Some(3))),
      alloc.clone(),
    );
    assert!(catch_unwind(AssertUnwindSafe(|| drop(label))).is_err());
    assert_eq!(drops.get(), len);
    alloc.assert_empty();
  }
}
