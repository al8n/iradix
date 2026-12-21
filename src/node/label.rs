//! Short compressed paths live directly in the edge. Longer paths retain the
//! raw parts of a vector so both representations can share one allocator.

use core::{
  alloc::Allocator,
  mem::{ManuallyDrop, MaybeUninit},
  ops::Deref,
  ptr::{self, NonNull},
  slice,
};
use std::vec::Vec;

pub(crate) const LABEL_INLINE: usize = 16;

union LabelData<C> {
  inline: ManuallyDrop<[MaybeUninit<C>; LABEL_INLINE]>,
  heap: (NonNull<C>, usize),
}

pub(crate) struct Label<C, A: Allocator> {
  // 0..=LABEL_INLINE is the initialized inline length. Larger values are
  // vector capacities, including usize::MAX for zero-sized components.
  cap_or_len: usize,
  data: LabelData<C>,
  alloc: ManuallyDrop<A>,
}

// SAFETY: The label exclusively owns its elements, buffer and allocator.
unsafe impl<C: Send, A: Allocator + Send> Send for Label<C, A> {}
// SAFETY: Shared access exposes only shared borrows of elements and allocator.
unsafe impl<C: Sync, A: Allocator + Sync> Sync for Label<C, A> {}

struct InlineGuard<'a, C> {
  slots: &'a mut [MaybeUninit<C>; LABEL_INLINE],
  written: usize,
}

impl<C> Drop for InlineGuard<'_, C> {
  fn drop(&mut self) {
    // SAFETY: Each successful write advances written exactly once.
    unsafe {
      ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
        self.slots.as_mut_ptr().cast::<C>(),
        self.written,
      ));
    }
  }
}

struct AllocDropGuard<'a, A>(&'a mut ManuallyDrop<A>);

impl<A> Drop for AllocDropGuard<'_, A> {
  fn drop(&mut self) {
    // SAFETY: Only the inline drop path installs this guard, exactly once.
    unsafe { ManuallyDrop::drop(self.0) }
  }
}

impl<C, A: Allocator> Label<C, A> {
  #[inline]
  pub(crate) fn new_in(alloc: A) -> Self {
    Self {
      cap_or_len: 0,
      data: LabelData {
        inline: ManuallyDrop::new([const { MaybeUninit::uninit() }; LABEL_INLINE]),
      },
      alloc: ManuallyDrop::new(alloc),
    }
  }

  #[inline]
  pub(crate) fn with_capacity_in(cap: usize, alloc: A) -> Self {
    if cap <= LABEL_INLINE {
      Self::new_in(alloc)
    } else {
      Self::from_heap_vec(Vec::with_capacity_in(cap, alloc))
    }
  }

  #[inline]
  fn from_heap_vec(vec: Vec<C, A>) -> Self {
    debug_assert!(vec.capacity() > LABEL_INLINE);
    let (ptr, len, cap, alloc) = vec.into_parts_with_allocator();
    Self {
      cap_or_len: cap,
      data: LabelData { heap: (ptr, len) },
      alloc: ManuallyDrop::new(alloc),
    }
  }

  pub(crate) fn from_iter_in<I: IntoIterator<Item = C>>(iter: I, alloc: A) -> Self {
    let mut iter = iter.into_iter();
    let lower = iter.size_hint().0;
    if lower > LABEL_INLINE {
      let mut vec = Vec::with_capacity_in(lower, alloc);
      vec.extend(iter);
      return Self::from_heap_vec(vec);
    }

    // Keep alloc separate from the guard. It belongs to the vector as soon
    // as we call with_capacity_in, even if that call unwinds.
    let mut slots = [const { MaybeUninit::uninit() }; LABEL_INLINE];
    let mut guard = InlineGuard {
      slots: &mut slots,
      written: 0,
    };
    while let Some(item) = iter.next() {
      if guard.written == LABEL_INLINE {
        let mut vec = Vec::with_capacity_in(LABEL_INLINE * 2, alloc);
        // SAFETY: All inline slots are initialized. The fresh vector has
        // sufficient disjoint space. No user code runs during the transfer.
        unsafe {
          ptr::copy_nonoverlapping(
            guard.slots.as_ptr().cast::<C>(),
            vec.as_mut_ptr(),
            LABEL_INLINE,
          );
          vec.set_len(LABEL_INLINE);
        }
        guard.written = 0;
        vec.push(item);
        vec.extend(iter);
        return Self::from_heap_vec(vec);
      }
      guard.slots[guard.written].write(item);
      guard.written += 1;
    }
    let len = core::mem::take(&mut guard.written);
    drop(guard);
    Self {
      cap_or_len: len,
      data: LabelData {
        inline: ManuallyDrop::new(slots),
      },
      alloc: ManuallyDrop::new(alloc),
    }
  }

  #[inline]
  pub(crate) fn from_slice_cloned_in(slice: &[C], alloc: A) -> Self
  where
    C: Clone,
  {
    if slice.len() <= LABEL_INLINE {
      return Self::from_iter_in(slice.iter().cloned(), alloc);
    }
    let mut vec = Vec::with_capacity_in(slice.len(), alloc);
    vec.extend_from_slice(slice);
    Self::from_heap_vec(vec)
  }

  /// Moves a complete label into previously reserved space.
  pub(crate) fn append_moved(&mut self, mut other: Self) {
    let len = self.len();
    let count = other.len();
    let capacity = self.cap_or_len.max(LABEL_INLINE);
    assert!(count <= capacity - len);
    // SAFETY: Both labels exclusively own their storage. Copy only the
    // initialized prefix into spare space, then transfer drop responsibility
    // without changing either heap capacity.
    unsafe {
      let dst = if self.cap_or_len <= LABEL_INLINE {
        (&raw mut self.data.inline).cast::<C>()
      } else {
        self.data.heap.0.as_ptr()
      };
      ptr::copy_nonoverlapping(other.as_slice().as_ptr(), dst.add(len), count);
      self.set_len(len + count);
      other.set_len(0);
    }
  }

  // SAFETY: The caller must own exactly len initialized elements in the active arm.
  unsafe fn set_len(&mut self, len: usize) {
    if self.cap_or_len <= LABEL_INLINE {
      self.cap_or_len = len;
    } else {
      // SAFETY: The capacity tag selects the heap arm.
      self.data.heap = (unsafe { self.data.heap.0 }, len);
    }
  }

  #[inline]
  pub(crate) fn as_slice(&self) -> &[C] {
    // SAFETY: The tag selects the active arm. Only the initialized prefix
    // is exposed, and the vector pointer retains its original provenance.
    unsafe {
      if self.cap_or_len <= LABEL_INLINE {
        slice::from_raw_parts((&raw const self.data.inline).cast::<C>(), self.cap_or_len)
      } else {
        let (ptr, len) = self.data.heap;
        slice::from_raw_parts(ptr.as_ptr(), len)
      }
    }
  }

  #[inline]
  pub(crate) fn len(&self) -> usize {
    self.as_slice().len()
  }

  #[inline]
  pub(crate) fn is_empty(&self) -> bool {
    self.len() == 0
  }
}

impl<C: Clone, A: Allocator + Clone> Clone for Label<C, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self::from_slice_cloned_in(self.as_slice(), A::clone(&self.alloc))
  }
}

impl<C, A: Allocator> Deref for Label<C, A> {
  type Target = [C];

  #[inline]
  fn deref(&self) -> &[C] {
    self.as_slice()
  }
}

impl<C, A: Allocator> Drop for Label<C, A> {
  fn drop(&mut self) {
    let cap_or_len = core::mem::take(&mut self.cap_or_len);
    if cap_or_len <= LABEL_INLINE {
      let _guard = AllocDropGuard(&mut self.alloc);
      // SAFETY: The old tag is the initialized inline length. Slice drop
      // also drops the remaining elements if one destructor panics.
      unsafe {
        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
          (&raw mut self.data.inline).cast::<C>(),
          cap_or_len,
        ));
      }
    } else {
      // SAFETY: These are the original vector parts and allocator, with
      // length adjusted only by moves into or out of initialized storage.
      unsafe {
        let (ptr, len) = self.data.heap;
        let alloc = ManuallyDrop::take(&mut self.alloc);
        drop(Vec::from_parts_in(ptr, len, cap_or_len, alloc));
      }
    }
  }
}
