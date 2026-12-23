//! Short compressed paths live directly in the edge. Longer paths retain the
//! raw parts of a vector so both representations can share one allocator.

use core::{
  alloc::{Allocator, Layout},
  mem::{ManuallyDrop, MaybeUninit},
  ops::Deref,
  ptr::{self, NonNull},
  slice,
};
use std::vec::Vec;

use super::store::{NoRoom, reserve, reserve_exact};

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

/// Pushes what is left of an iterator that need not know its length.
fn push_all<C, A: Allocator>(
  vec: &mut Vec<C, A>,
  iter: impl Iterator<Item = C>,
) -> Result<(), NoRoom> {
  for item in iter {
    reserve(vec, 1)?;
    vec.push(item);
  }
  Ok(())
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
  pub(crate) fn with_capacity_in(cap: usize, alloc: A) -> Result<Self, NoRoom> {
    if cap <= LABEL_INLINE {
      Ok(Self::new_in(alloc))
    } else {
      let mut vec = Vec::new_in(alloc);
      reserve_exact(&mut vec, cap)?;
      Ok(Self::from_heap_vec(vec))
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

  pub(crate) fn from_iter_in<I: IntoIterator<Item = C>>(iter: I, alloc: A) -> Result<Self, NoRoom> {
    let mut iter = iter.into_iter();
    let lower = iter.size_hint().0;
    if lower > LABEL_INLINE {
      let mut vec = Vec::new_in(alloc);
      reserve_exact(&mut vec, lower)?;
      // There is room for so many, so this does not grow the vector, and it is faster.
      vec.extend(iter.by_ref().take(lower));
      push_all(&mut vec, iter)?;
      return Ok(Self::from_heap_vec(vec));
    }

    // Keep alloc separate from the guard. It belongs to the vector as soon
    // as there is one, also when the vector finds no room or unwinds.
    let mut slots = [const { MaybeUninit::uninit() }; LABEL_INLINE];
    let mut guard = InlineGuard {
      slots: &mut slots,
      written: 0,
    };
    while let Some(item) = iter.next() {
      if guard.written == LABEL_INLINE {
        let mut vec = Vec::new_in(alloc);
        reserve_exact(&mut vec, LABEL_INLINE * 2)?;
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
        push_all(&mut vec, iter)?;
        return Ok(Self::from_heap_vec(vec));
      }
      guard.slots[guard.written].write(item);
      guard.written += 1;
    }
    let len = core::mem::take(&mut guard.written);
    drop(guard);
    Ok(Self {
      cap_or_len: len,
      data: LabelData {
        inline: ManuallyDrop::new(slots),
      },
      alloc: ManuallyDrop::new(alloc),
    })
  }

  #[inline]
  pub(crate) fn from_slice_cloned_in(slice: &[C], alloc: A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    if slice.len() <= LABEL_INLINE {
      return Self::from_iter_in(slice.iter().cloned(), alloc);
    }
    let mut vec = Vec::new_in(alloc);
    reserve_exact(&mut vec, slice.len())?;
    vec.extend_from_slice(slice);
    Ok(Self::from_heap_vec(vec))
  }

  /// A copy of both slices, one behind the other.
  pub(crate) fn joined_in(first: &[C], second: &[C], alloc: A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let len = first.len() + second.len();
    if len <= LABEL_INLINE {
      return Self::from_iter_in(first.iter().chain(second).cloned(), alloc);
    }
    let mut vec = Vec::new_in(alloc);
    reserve_exact(&mut vec, len)?;
    vec.extend_from_slice(first);
    vec.extend_from_slice(second);
    Ok(Self::from_heap_vec(vec))
  }

  #[inline]
  pub(crate) fn try_clone(&self) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    Self::from_slice_cloned_in(self.as_slice(), A::clone(&self.alloc))
  }

  /// Moves the components from `at` on into a label of their own. Until this has
  /// made the room for them, nothing has moved.
  pub(crate) fn split_off(&mut self, at: usize) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let count = self.len().checked_sub(at).expect("split behind the end");
    let mut tail = Self::with_capacity_in(count, A::clone(&self.alloc))?;
    // SAFETY: Both labels exclusively own their storage, and the fresh one has
    // room for count components. They change owner with the two lengths.
    unsafe {
      let from = self.as_slice().as_ptr().add(at);
      ptr::copy_nonoverlapping(from, tail.start(), count);
      self.set_len(at);
      tail.set_len(count);
    }
    Ok(tail)
  }

  /// Makes room for a suffix without cloning the allocator or any component. The
  /// old buffer is freed last, when the label has the new one.
  pub(crate) fn reserve(&mut self, additional: usize) -> Result<(), NoRoom> {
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
      return Ok(());
    }

    let capacity = self.cap_or_len.max(LABEL_INLINE);
    if required <= capacity {
      return Ok(());
    }
    let layout = Layout::array::<C>(required).expect("label capacity overflow");
    let Ok(ptr) = self.alloc.allocate(layout) else {
      return Err(NoRoom::new(layout));
    };
    let ptr = ptr.cast::<C>();
    let old = self.is_spilled().then(|| {
      let layout = Layout::array::<C>(capacity).expect("label capacity overflow");
      // SAFETY: The capacity tag selects the heap arm.
      (unsafe { self.data.heap.0 }, layout)
    });
    // SAFETY: The fresh allocation is disjoint and holds at least len
    // elements. They change owner when the tag and the pointer do.
    unsafe { ptr::copy_nonoverlapping(self.as_slice().as_ptr(), ptr.as_ptr(), len) };
    self.data.heap = (ptr, len);
    self.cap_or_len = required;
    if let Some((old, layout)) = old {
      // SAFETY: The old buffer came from this allocator with this layout, and its
      // elements have moved.
      unsafe { self.alloc.deallocate(old.cast(), layout) };
    }
    Ok(())
  }

  /// Moves all components of `other` behind the own ones, into reserved space.
  /// `other` keeps its buffer.
  pub(crate) fn append(&mut self, other: &mut Self) {
    let len = self.len();
    let count = other.len();
    let capacity = self.cap_or_len.max(LABEL_INLINE);
    assert!(count <= capacity - len);
    // SAFETY: Both labels exclusively own their storage. Copy only the
    // initialized prefix into spare space, then transfer drop responsibility
    // without changing either heap capacity.
    unsafe {
      let to = self.start().add(len);
      ptr::copy_nonoverlapping(other.as_slice().as_ptr(), to, count);
      self.set_len(len + count);
      other.set_len(0);
    }
  }

  /// The place of the first component, there or not.
  #[inline]
  fn start(&mut self) -> *mut C {
    if self.is_spilled() {
      // SAFETY: The capacity tag selects the heap arm.
      unsafe { self.data.heap.0 }.as_ptr()
    } else {
      (&raw mut self.data.inline).cast::<C>()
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
