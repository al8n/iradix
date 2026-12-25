//! How many links there are to a node.

use core::cell::Cell;

#[cfg(not(all(test, loom)))]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(all(test, loom))]
use loom::sync::atomic::{AtomicUsize, Ordering};

/// How the links to a node are counted.
pub(crate) trait Counter {
  type Count;

  /// The count of a node with one link.
  fn one() -> Self::Count;

  /// The number of links. Whoever reads 1 also sees all that earlier owners did.
  fn get(count: &Self::Count) -> usize;

  /// Adds a link. Aborts at `isize::MAX`.
  fn raise(count: &Self::Count);

  /// Takes a link away. `true` for the last owner, who then also sees all that
  /// the other owners did.
  fn lower(count: &Self::Count) -> bool;

  /// Fails the Loom model if another thread can still reach the count.
  #[cfg(all(test, loom))]
  fn assert_alone(count: &mut Self::Count);
}

pub(crate) struct ArcKind;
pub(crate) struct RcKind;

// A panic cannot unwind across this ABI, including in alloc-only builds.
#[cold]
extern "C" fn abort_refcount_overflow() -> ! {
  panic!("reference count overflow");
}

impl Counter for ArcKind {
  type Count = AtomicUsize;

  #[inline]
  fn one() -> AtomicUsize {
    AtomicUsize::new(1)
  }

  #[inline]
  fn get(count: &AtomicUsize) -> usize {
    count.load(Ordering::Acquire)
  }

  #[inline]
  fn raise(count: &AtomicUsize) {
    let old = count.fetch_add(1, Ordering::Relaxed);
    if old >= isize::MAX as usize {
      abort_refcount_overflow();
    }
  }

  #[inline]
  fn lower(count: &AtomicUsize) -> bool {
    if count.fetch_sub(1, Ordering::Release) != 1 {
      return false;
    }
    // Synchronize with prior owners' releases through the same atomic.
    let _ = count.load(Ordering::Acquire);
    true
  }

  #[cfg(all(test, loom))]
  fn assert_alone(count: &mut AtomicUsize) {
    count.with_mut(|_| {});
  }
}

impl Counter for RcKind {
  type Count = Cell<usize>;

  #[inline]
  fn one() -> Cell<usize> {
    Cell::new(1)
  }

  #[inline]
  fn get(count: &Cell<usize>) -> usize {
    count.get()
  }

  #[inline]
  fn raise(count: &Cell<usize>) {
    let old = count.get();
    if old >= isize::MAX as usize {
      abort_refcount_overflow();
    }
    count.set(old + 1);
  }

  #[inline]
  fn lower(count: &Cell<usize>) -> bool {
    let left = count.get() - 1;
    count.set(left);
    left == 0
  }

  #[cfg(all(test, loom))]
  fn assert_alone(_: &mut Cell<usize>) {}
}
