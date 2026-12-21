//! Strong-only ownership. The allocation holds its allocator, so a child link
//! stays one word even when the allocator carries state.

use core::{
  alloc::{Allocator, Layout},
  cell::Cell,
  marker::PhantomData,
  ops::Deref,
  ptr::{self, NonNull},
  sync::atomic::{AtomicUsize, Ordering},
};
use std::alloc::handle_alloc_error;

pub(crate) trait NodePtr: Sized {
  type Ptr<T, A: Allocator>: Deref<Target = T> + Clone;

  fn new_in<T, A: Allocator>(value: T, alloc: A) -> Self::Ptr<T, A>;
  fn get_mut<T, A: Allocator>(this: &mut Self::Ptr<T, A>) -> Option<&mut T>;
  fn make_mut_in<'a, T: Clone, A: Allocator + Clone>(
    this: &'a mut Self::Ptr<T, A>,
    alloc: &A,
  ) -> &'a mut T;
  fn ptr_eq<T, A: Allocator>(a: &Self::Ptr<T, A>, b: &Self::Ptr<T, A>) -> bool;
  #[cfg(test)]
  fn strong_count<T, A: Allocator>(this: &Self::Ptr<T, A>) -> usize;
}

pub(crate) struct ArcKind;
pub(crate) struct RcKind;

struct ArcInner<T, A> {
  strong: AtomicUsize,
  alloc: A,
  data: T,
}

#[repr(transparent)]
pub(crate) struct NodeArc<T, A: Allocator> {
  ptr: NonNull<ArcInner<T, A>>,
  phantom: PhantomData<ArcInner<T, A>>,
}

// SAFETY: Counts are atomic. Any owner can share the data and the last owner
// can destroy both the data and the allocator on its thread.
unsafe impl<T: Send + Sync, A: Allocator + Send + Sync> Send for NodeArc<T, A> {}
// SAFETY: A shared borrow permits both dereferencing and cloning an owner.
unsafe impl<T: Send + Sync, A: Allocator + Send + Sync> Sync for NodeArc<T, A> {}

struct RcInner<T, A> {
  strong: Cell<usize>,
  alloc: A,
  data: T,
}

#[repr(transparent)]
pub(crate) struct NodeRc<T, A: Allocator> {
  ptr: NonNull<RcInner<T, A>>,
  phantom: PhantomData<RcInner<T, A>>,
}

// A panic cannot unwind across this ABI, including in alloc-only builds.
#[cold]
extern "C" fn abort_refcount_overflow() -> ! {
  panic!("reference count overflow");
}

trait InnerBlock: Sized {
  /// # Safety
  /// The caller must own the live block exclusively. Its data must have
  /// finished dropping (possibly by unwinding) and its allocator must be live.
  unsafe fn deallocate_block(ptr: NonNull<Self>);
}

#[repr(transparent)]
struct DeallocGuard<I: InnerBlock> {
  ptr: NonNull<I>,
}

impl<I: InnerBlock> Drop for DeallocGuard<I> {
  fn drop(&mut self) {
    // SAFETY: Only the last owner installs this guard. Data drop has exited
    // and left the allocator in the block on both return and unwind.
    unsafe { I::deallocate_block(self.ptr) }
  }
}

macro_rules! impl_node_ptr {
  ($kind:ident, $owner:ident, $inner:ident, $counter:ty) => {
    impl<T, A: Allocator> InnerBlock for $inner<T, A> {
      // Keep the by-value allocator out of recursive drop frames.
      #[inline(never)]
      unsafe fn deallocate_block(ptr: NonNull<Self>) {
        // SAFETY: Move the live allocator out exactly once so its receiver
        // stays valid while it frees the block with its original layout.
        unsafe {
          let alloc = ptr::read(&raw const (*ptr.as_ptr()).alloc);
          alloc.deallocate(ptr.cast(), Layout::new::<Self>());
        }
      }
    }

    impl<T, A: Allocator> $owner<T, A> {
      #[inline]
      pub(crate) fn new_in(value: T, alloc: A) -> Self {
        let layout = Layout::new::<$inner<T, A>>();
        let ptr = alloc
          .allocate(layout)
          .unwrap_or_else(|_| handle_alloc_error(layout))
          .cast::<$inner<T, A>>();
        // SAFETY: The count makes the layout nonzero. We own the entire
        // aligned block and initialize all fields before publishing the link.
        unsafe {
          ptr.as_ptr().write($inner {
            strong: <$counter>::new(1),
            alloc,
            data: value,
          });
        }
        Self {
          ptr,
          phantom: PhantomData,
        }
      }

      #[inline]
      fn strong(&self) -> &$counter {
        // SAFETY: A live owner keeps the count alive. Borrow only this field,
        // so another owner's last decrement can end before data is mutated.
        unsafe {
          let strong = &raw const (*self.ptr.as_ptr()).strong;
          &*strong
        }
      }

      #[inline]
      fn get_mut(this: &mut Self) -> Option<&mut T> {
        if this.strong_count() != 1 {
          return None;
        }
        // SAFETY: No weak links can create new owners. The sole link is
        // borrowed exclusively and the count observes prior owners' releases.
        unsafe {
          let data = &raw mut (*this.ptr.as_ptr()).data;
          Some(&mut *data)
        }
      }

      #[inline]
      fn make_mut_in<'a>(this: &'a mut Self, alloc: &A) -> &'a mut T
      where
        T: Clone,
        A: Clone,
      {
        if this.strong_count() != 1 {
          let cloned = (**this).clone();
          *this = Self::new_in(cloned, alloc.clone());
        }
        // SAFETY: Either the uniqueness check succeeded or we just created
        // the only link to a fresh block.
        unsafe {
          let data = &raw mut (*this.ptr.as_ptr()).data;
          &mut *data
        }
      }

      #[inline]
      pub(crate) fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.ptr == b.ptr
      }

      #[inline(never)]
      fn drop_slow(&mut self) {
        let _guard = DeallocGuard { ptr: self.ptr };
        let ptr = self.ptr.as_ptr();
        // SAFETY: The last owner has exclusive access to data. Drop only
        // that field, leaving the block and its allocator live for the guard.
        unsafe { ptr::drop_in_place(&raw mut (*ptr).data) }
      }
    }

    impl<T, A: Allocator> Deref for $owner<T, A> {
      type Target = T;

      #[inline]
      fn deref(&self) -> &T {
        // SAFETY: This owner keeps data live and prevents exclusive access.
        unsafe {
          let data = &raw const (*self.ptr.as_ptr()).data;
          &*data
        }
      }
    }

    impl NodePtr for $kind {
      type Ptr<T, A: Allocator> = $owner<T, A>;

      #[inline]
      fn new_in<T, A: Allocator>(value: T, alloc: A) -> Self::Ptr<T, A> {
        $owner::new_in(value, alloc)
      }

      #[inline]
      fn get_mut<T, A: Allocator>(this: &mut Self::Ptr<T, A>) -> Option<&mut T> {
        $owner::get_mut(this)
      }

      #[inline]
      fn make_mut_in<'a, T: Clone, A: Allocator + Clone>(
        this: &'a mut Self::Ptr<T, A>,
        alloc: &A,
      ) -> &'a mut T {
        $owner::make_mut_in(this, alloc)
      }

      #[inline]
      fn ptr_eq<T, A: Allocator>(a: &Self::Ptr<T, A>, b: &Self::Ptr<T, A>) -> bool {
        $owner::ptr_eq(a, b)
      }

      #[cfg(test)]
      fn strong_count<T, A: Allocator>(this: &Self::Ptr<T, A>) -> usize {
        this.strong_count()
      }
    }
  };
}

impl_node_ptr!(ArcKind, NodeArc, ArcInner, AtomicUsize);
impl_node_ptr!(RcKind, NodeRc, RcInner, Cell<usize>);

impl<T, A: Allocator> NodeArc<T, A> {
  #[inline]
  fn strong_count(&self) -> usize {
    self.strong().load(Ordering::Acquire)
  }
}

impl<T, A: Allocator> Clone for NodeArc<T, A> {
  #[inline]
  fn clone(&self) -> Self {
    let old = self.strong().fetch_add(1, Ordering::Relaxed);
    if old >= isize::MAX as usize {
      abort_refcount_overflow();
    }
    Self {
      ptr: self.ptr,
      phantom: PhantomData,
    }
  }
}

impl<T, A: Allocator> Drop for NodeArc<T, A> {
  #[inline]
  fn drop(&mut self) {
    let strong = self.strong();
    if strong.fetch_sub(1, Ordering::Release) != 1 {
      return;
    }
    // Synchronize with prior owners' releases through the same atomic.
    let _ = strong.load(Ordering::Acquire);
    self.drop_slow();
  }
}

impl<T, A: Allocator> NodeRc<T, A> {
  #[inline]
  fn strong_count(&self) -> usize {
    self.strong().get()
  }
}

impl<T, A: Allocator> Clone for NodeRc<T, A> {
  #[inline]
  fn clone(&self) -> Self {
    let count = self.strong_count();
    if count >= isize::MAX as usize {
      abort_refcount_overflow();
    }
    self.strong().set(count + 1);
    Self {
      ptr: self.ptr,
      phantom: PhantomData,
    }
  }
}

impl<T, A: Allocator> Drop for NodeRc<T, A> {
  #[inline]
  fn drop(&mut self) {
    let remaining = self.strong_count() - 1;
    self.strong().set(remaining);
    if remaining == 0 {
      self.drop_slow();
    }
  }
}

#[test]
#[cfg_attr(miri, ignore = "requires a subprocess to observe an abort")]
fn arc_clone_refcount_ceiling() {
  const CHILD: &str = "IRADIX_TEST_ARC_OVERFLOW";
  let owner = NodeArc::new_in((), std::alloc::Global);
  let ceiling = isize::MAX as usize;
  if std::env::var_os(CHILD).is_some() {
    owner.strong().store(ceiling, Ordering::Relaxed);
    drop(owner.clone());
    owner.strong().store(1, Ordering::Relaxed);
    return;
  }

  // The last legal increment succeeds. Restore the real count before drop.
  owner.strong().store(ceiling - 1, Ordering::Relaxed);
  let last = owner.clone();
  assert_eq!(last.strong_count(), ceiling);
  owner.strong().store(2, Ordering::Relaxed);
  drop((last, owner));

  // The overflow handler cannot unwind through its C ABI.
  let output = std::process::Command::new(std::env::current_exe().unwrap())
    .args([
      "--exact",
      "node::ptr::arc_clone_refcount_ceiling",
      "--nocapture",
    ])
    .env(CHILD, "1")
    .output()
    .unwrap();
  assert!(!output.status.success());
  assert!(String::from_utf8_lossy(&output.stderr).contains("reference count overflow"));
}
