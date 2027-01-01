//! Tests of the trie as a whole, and what the tests of its parts share.

use super::{RcKind, Root, SliceWalk};
use crate::{Component, SharedAllocator};
use core::{
  alloc::{AllocError, Allocator, Layout},
  cell::Cell,
  ptr::NonNull,
};
use std::{
  alloc::System,
  panic::{AssertUnwindSafe, catch_unwind},
  rc::Rc,
};

mod cursors;
mod edits;
mod failures;
#[cfg(loom)]
mod interleavings;
mod teardown;
mod values;
mod versions;

#[derive(Default)]
pub(super) struct Stats {
  allocations: Cell<usize>,
  /// From here on an allocation is an error of the test.
  sealed: Cell<bool>,
  /// How many more allocations there is room for, if not for all.
  room: Cell<Option<usize>>,
  fail_clone_at: Cell<Option<usize>>,
  deallocations: Cell<usize>,
  /// The deallocation that unwinds, after it has freed its memory.
  fail_deallocation_at: Cell<Option<usize>>,
  live: Cell<usize>,
  bytes: Cell<usize>,
  clones: Cell<usize>,
}

pub(super) type BigAlloc = StatefulAlloc<8>;

pub(super) struct StatefulAlloc<const N: usize> {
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
  /// From here on there is room for so many more allocations, or for all.
  pub(super) fn set_room(&self, allocations: Option<usize>) {
    self.stats.room.set(allocations);
  }

  /// The blocks that are allocated now.
  pub(super) fn live(&self) -> usize {
    self.stats.live.get()
  }

  /// The bytes in them.
  pub(super) fn bytes(&self) -> usize {
    self.stats.bytes.get()
  }

  /// All allocations up to now.
  pub(super) fn allocations(&self) -> usize {
    self.stats.allocations.get()
  }

  /// All clones up to now.
  pub(super) fn clones(&self) -> usize {
    self.stats.clones.get()
  }

  /// The clones that are left, with this one.
  pub(super) fn owners(&self) -> usize {
    Rc::strong_count(&self.stats)
  }

  pub(super) fn assert_empty(&self) {
    assert_eq!((self.live(), self.bytes(), self.owners()), (0, 0, 1));
  }
}

// SAFETY: All clones delegate to System with the original pointer and layout.
unsafe impl<const N: usize> Allocator for StatefulAlloc<N> {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    assert!(!self.stats.sealed.get(), "allocation");
    if let Some(room) = self.stats.room.get() {
      let left = room.checked_sub(1).ok_or(AllocError)?;
      self.stats.room.set(Some(left));
    }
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

// SAFETY: All clones delegate to System, and share their numbers. One can unwind, which the
// trait forbids: a trie stays right even then, and the tests check that.
unsafe impl<const N: usize> SharedAllocator for StatefulAlloc<N> {}

/// The walk of a key whose components lie side by side.
pub(super) fn walk<C: Component>(key: &[C]) -> SliceWalk<'_, C> {
  SliceWalk::new(key)
}

/// Counts its drops. The clone of number 3 unwinds, and the drop of the number that it
/// is told.
pub(super) struct Tracked<'a> {
  pub(super) id: usize,
  drops: &'a Cell<usize>,
  panic_on_drop: Option<usize>,
}

impl<'a> Tracked<'a> {
  pub(super) fn new(id: usize, drops: &'a Cell<usize>, panic_on_drop: Option<usize>) -> Self {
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
    match (base.link(), work.link()) {
      (None, None) => {}
      (Some(a), Some(b)) => assert!(a.ptr_eq(b)),
      _ => panic!("root presence changed"),
    }
  }

  let alloc = BigAlloc::default();
  let mut base = Tree::new_in(alloc.clone());
  check(&base, |work| {
    work.insert(walk(b"first"), 1).unwrap();
  });
  base.insert(walk(b"a"), 1).unwrap();
  base.insert(walk(b"abc"), 2).unwrap();
  base.insert(walk(b"abd"), 3).unwrap();
  base.insert(walk(b"xyz"), 4).unwrap();
  check(&base, |work| {
    work.insert(walk(b"abe"), 5).unwrap();
  });
  check(&base, |work| {
    work.upsert_with(walk(b"xz"), |_| Some(5)).unwrap();
  });
  check(&base, |work| {
    work.remove_descendants(walk(b"ab")).unwrap();
  });
  check(&base, |work| {
    work.delete_prefix(walk(b"abc")).unwrap();
  });
  check(&base, |work| {
    drop(work.drain_descendants(walk(b"ab")).unwrap());
  });
  check(&base, |work| {
    drop(work.drain_prefix(walk(b"abc")).unwrap());
  });
  drop(base);
  alloc.assert_empty();
}
