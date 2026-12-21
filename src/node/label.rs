//! Short compressed paths live directly in the edge. Longer paths retain the
//! raw parts of a vector so both representations can share one allocator.

use core::{
  alloc::{Allocator, Layout},
  mem::{ManuallyDrop, MaybeUninit},
  ops::Deref,
  ptr::{self, NonNull},
  slice,
};
use std::{alloc::handle_alloc_error, vec::Vec};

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

struct HeapDropGuard<'a, C, A: Allocator> {
  ptr: NonNull<C>,
  cap: usize,
  alloc: &'a mut ManuallyDrop<A>,
}

impl<C, A: Allocator> Drop for HeapDropGuard<'_, C, A> {
  fn drop(&mut self) {
    // SAFETY: Slice drop has released the elements, even on unwind. This
    // guard alone owns the remaining buffer and the live allocator.
    unsafe { deallocate_heap(self.ptr, self.cap, self.alloc) }
  }
}

// Keep the by-value allocator off the stack while components drop recursively.
// SAFETY: The parts must describe an empty vector. The allocator slot must
// be live on entry and must never be read or dropped again.
#[inline(never)]
unsafe fn deallocate_heap<C, A: Allocator>(
  ptr: NonNull<C>,
  cap: usize,
  alloc_slot: &mut ManuallyDrop<A>,
) {
  // SAFETY: Both Vec and reserve use the same layout for this capacity.
  // The empty Vec frees the buffer (if C is nonzero-sized) and drops A once.
  unsafe {
    let alloc = ManuallyDrop::take(alloc_slot);
    drop(Vec::from_parts_in(ptr, 0, cap, alloc));
  }
}

impl<C, A: Allocator> Label<C, A> {
  #[cfg(test)]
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

  #[cfg(test)]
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

  /// Makes room for a suffix without cloning the allocator or any component.
  pub(crate) fn reserve(&mut self, additional: usize) {
    let len = self.len();
    let required = len
      .checked_add(additional)
      .expect("label capacity overflow");
    if size_of::<C>() == 0 {
      if !self.is_spilled() && required > LABEL_INLINE {
        // Match Vec's aligned, allocation-free representation for ZSTs.
        self.data.heap = (NonNull::dangling(), len);
        self.cap_or_len = usize::MAX;
      }
      return;
    }

    if !self.is_spilled() {
      if required <= LABEL_INLINE {
        return;
      }
      let layout = Layout::array::<C>(required).expect("label capacity overflow");
      let ptr = self
        .alloc
        .allocate(layout)
        .unwrap_or_else(|_| handle_alloc_error(layout))
        .cast::<C>();
      // SAFETY: The fresh allocation is disjoint and holds at least len
      // elements. Transfer the initialized prefix before changing the tag.
      unsafe {
        ptr::copy_nonoverlapping((&raw const self.data.inline).cast::<C>(), ptr.as_ptr(), len);
      }
      self.data.heap = (ptr, len);
      self.cap_or_len = required;
    } else if required > self.cap_or_len {
      let old_cap = self.cap_or_len;
      let old_layout = Layout::array::<C>(old_cap).expect("label capacity overflow");
      let new_layout = Layout::array::<C>(required).expect("label capacity overflow");
      // SAFETY: The heap arm owns a live block from this allocator with
      // old_layout. Growth preserves the initialized prefix and alignment.
      let new_ptr = unsafe {
        let old_ptr = self.data.heap.0;
        self.alloc.grow(old_ptr.cast(), old_layout, new_layout)
      }
      .unwrap_or_else(|_| handle_alloc_error(new_layout))
      .cast::<C>();
      self.data.heap = (new_ptr, len);
      self.cap_or_len = required;
    }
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
      let dst = if !self.is_spilled() {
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
    if !self.is_spilled() {
      self.cap_or_len = len;
    } else {
      // SAFETY: The capacity tag selects the heap arm.
      self.data.heap = (unsafe { self.data.heap.0 }, len);
    }
  }

  #[inline]
  fn is_spilled(&self) -> bool {
    self.cap_or_len > LABEL_INLINE
  }

  #[inline]
  pub(crate) fn as_slice(&self) -> &[C] {
    // SAFETY: The tag selects the active arm. Only the initialized prefix
    // is exposed, and the vector pointer retains its original provenance.
    unsafe {
      let (ptr, len) = if self.is_spilled() {
        let (ptr, len) = self.data.heap;
        (ptr.as_ptr().cast_const(), len)
      } else {
        ((&raw const self.data.inline).cast::<C>(), self.cap_or_len)
      };
      slice::from_raw_parts(ptr, len)
    }
  }

  #[inline]
  pub(crate) fn len(&self) -> usize {
    if self.is_spilled() {
      // SAFETY: The capacity tag selects the heap arm.
      unsafe { self.data.heap.1 }
    } else {
      self.cap_or_len
    }
  }

  /// Stored edges always have at least one initialized component.
  #[inline]
  pub(crate) fn first_component(&self) -> &C {
    // SAFETY: Check the active arm's length before borrowing its first slot.
    unsafe {
      if self.is_spilled() {
        let (ptr, len) = self.data.heap;
        assert!(len != 0, "empty edge label");
        ptr.as_ref()
      } else {
        assert!(self.cap_or_len != 0, "empty edge label");
        &*(&raw const self.data.inline).cast::<C>()
      }
    }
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
      // SAFETY: The old tag selects the heap arm. The first len elements
      // are initialized and the pointer is aligned even for ZSTs.
      unsafe {
        let (ptr, len) = self.data.heap;
        let _guard = HeapDropGuard {
          ptr,
          cap: cap_or_len,
          alloc: &mut self.alloc,
        };
        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(ptr.as_ptr(), len));
      }
    }
  }
}
