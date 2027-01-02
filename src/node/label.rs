//! The components of an edge: in the edge itself if they fit there, else in a buffer.
//!
//! In an edge they are [`Parts`], which have no allocator and so cannot free
//! themselves. In hand they are a [`Label`], which can.
//!
//! # What always holds
//!
//! - **L1.** The first `len` components are initialized, and nothing behind them is
//!   read. They lie in the edge itself exactly if `room` without its top bit is 0, else
//!   in a buffer for so many components, and there is room for all of them. If they are
//!   bytes and lie in the edge, all 16 bytes there are initialized.
//! - **L2.** A buffer comes from an allocator of the trie. All of these are clones of one
//!   [`SharedAllocator`], so each can free what another one has given: [`Label::lend`] asks
//!   for that, and so does every new node. The callers in `trie/` have no other allocator
//!   than that of their `Root`.
//! - **L3.** Both hold whenever foreign code can run: `Clone` and destructors of
//!   components, iterators, and all functions of the allocator.
//!
//! When an edit is over, every label also lies in a place that [suits](Parts::suits) it:
//! what fits into an edge lies there, and no buffer is more than twice as large as its
//! label needs. This is a matter of memory and time, and nothing unsafe rests on it.

use core::{
  alloc::{Allocator, Layout},
  iter,
  mem::{self, ManuallyDrop, MaybeUninit},
  ops::Deref,
  ptr::{self, NonNull},
  slice,
};

use super::{
  bytes::{self, is_byte},
  room::NoRoom,
};
use crate::SharedAllocator;

#[cfg(test)]
mod tests;

/// The most components of a label.
const MOST: usize = (1 << 31) - 1;

/// The top bit of `room`.
const MARK: u32 = 1 << 31;

/// Components as they lie in an edge.
#[repr(C)]
pub(super) struct Parts<C> {
  len: u32,
  /// The components that the buffer has room for. 0: there is no buffer. The top bit is
  /// a mark for the edge around this, and means nothing here.
  room: u32,
  place: Place<C>,
}

#[repr(C)]
union Place<C> {
  /// This makes the place 16 bytes large. For components that are bytes all of it is
  /// initialized.
  bytes: [MaybeUninit<u8>; 16],
  /// This makes the place large and aligned enough for one component of any type.
  #[allow(dead_code, reason = "it is there for its size and alignment")]
  one: ManuallyDrop<MaybeUninit<C>>,
  buffer: NonNull<C>,
}

// SAFETY: The parts own their components and their buffer, as a vector does.
unsafe impl<C: Send> Send for Parts<C> {}
// SAFETY: A shared borrow gives nothing but shared borrows of the components.
unsafe impl<C: Sync> Sync for Parts<C> {}

impl<C> Parts<C> {
  /// How many components fit in the edge itself.
  pub(super) const INLINE: usize = match size_of::<C>() {
    0 => MOST,
    size => size_of::<Place<C>>() / size,
  };

  #[inline]
  const fn new() -> Self {
    Self {
      len: 0,
      room: 0,
      place: Place {
        bytes: [MaybeUninit::new(0); 16],
      },
    }
  }

  /// Copies of these components, if they are bytes and fit into the edge itself.
  #[inline]
  fn short(components: &[C]) -> Option<Self> {
    if !is_byte::<C>() || components.len() > Self::INLINE {
      return None;
    }
    let word = match components {
      [] => 0,
      _ => bytes::word(components, 0),
    };
    Some(Self {
      len: components.len() as u32,
      room: 0,
      place: Place {
        bytes: word.to_le_bytes().map(MaybeUninit::new),
      },
    })
  }

  /// The room in the buffer. 0: there is none.
  #[inline]
  const fn buffer_room(&self) -> usize {
    (self.room & !MARK) as usize
  }

  /// Whether the components lie in the edge itself, with no buffer.
  #[inline]
  pub(super) const fn is_inline(&self) -> bool {
    self.buffer_room() == 0
  }

  #[inline]
  fn room(&self) -> usize {
    match self.buffer_room() {
      0 => Self::INLINE,
      room => room,
    }
  }

  /// Whether this is the right place for so many components: the edge itself if they fit
  /// there, else a buffer that is not more than twice as large as they need.
  #[inline]
  pub(super) const fn suits(&self, len: usize) -> bool {
    match self.buffer_room() {
      0 => len <= Self::INLINE,
      room => Self::INLINE < len && room <= 2 * len,
    }
  }

  #[inline]
  pub(super) const fn mark(&self) -> bool {
    self.room & MARK != 0
  }

  #[inline]
  pub(super) const fn set_mark(&mut self, mark: bool) {
    self.room = self.room & !MARK | if mark { MARK } else { 0 };
  }

  /// The place of the first component, there or not.
  #[inline]
  fn start(&self) -> *const C {
    if self.buffer_room() == 0 {
      (&raw const self.place).cast()
    } else {
      // SAFETY: L1: there is a buffer.
      unsafe { self.place.buffer }.as_ptr()
    }
  }

  #[inline]
  fn start_mut(&mut self) -> *mut C {
    if self.buffer_room() == 0 {
      (&raw mut self.place).cast()
    } else {
      // SAFETY: L1: there is a buffer.
      unsafe { self.place.buffer }.as_ptr()
    }
  }

  /// The bytes in the edge, if the components are bytes and lie there. Those behind the
  /// components can be anything.
  #[inline]
  pub(super) fn word(&self) -> Option<u128> {
    if is_byte::<C>() && self.buffer_room() == 0 {
      // SAFETY: L1.
      let bytes = unsafe { (&raw const self.place).cast::<[u8; 16]>().read() };
      Some(u128::from_le_bytes(bytes))
    } else {
      None
    }
  }

  #[inline]
  pub(super) const fn len(&self) -> usize {
    self.len as usize
  }

  #[inline]
  pub(super) fn as_slice(&self) -> &[C] {
    // SAFETY: L1: so many components are initialized there. The place in the edge is
    // aligned for them, and so is a buffer.
    unsafe { slice::from_raw_parts(self.start(), self.len as usize) }
  }

  /// A copy, with the mark, if these are bytes that lie in the edge itself. It needs no
  /// room.
  #[inline]
  pub(super) fn copy_short(&self) -> Option<Self> {
    // SAFETY: L1. A copy of bytes is a clone of them, and there is no buffer that would
    // get a second owner.
    (is_byte::<C>() && self.buffer_room() == 0).then(|| unsafe { ptr::read(self) })
  }

  /// No components, and room for so many.
  #[inline]
  fn with_room<A: Allocator>(room: usize, alloc: &A) -> Result<Self, NoRoom> {
    if room <= Self::INLINE {
      return Ok(Self::new());
    }
    assert!(room <= MOST, "a label is too long");
    let layout = Layout::array::<C>(room).expect("a label is too long");
    match alloc.allocate(layout) {
      Ok(buffer) => Ok(Self {
        len: 0,
        room: room as u32,
        place: Place {
          buffer: buffer.cast(),
        },
      }),
      Err(_) => Err(NoRoom::new(layout)),
    }
  }

  /// Frees the buffer, if there is one, and not the components.
  ///
  /// # Safety
  ///
  /// `alloc` is an allocator of the trie (L2), and nobody uses the buffer any more.
  #[inline]
  unsafe fn free_buffer<A: Allocator>(&self, alloc: &A) {
    let room = self.buffer_room();
    if room != 0 {
      let layout = Layout::array::<C>(room).expect("it was made with it");
      // SAFETY: By the contract. L1 and L2: this is the layout that a clone of `alloc`
      // gave the buffer for.
      unsafe { alloc.deallocate(self.place.buffer.cast(), layout) };
    }
  }

  /// Drops the components and frees the buffer.
  ///
  /// # Safety
  ///
  /// `alloc` is an allocator of the trie (L2), and nobody uses the parts after this.
  #[inline]
  pub(super) unsafe fn destroy<A: Allocator>(&mut self, alloc: &A) {
    /// Frees the buffer when the components are gone, also if one of them unwinds.
    struct Buffer<'a, C, A: Allocator>(&'a mut Parts<C>, &'a A);

    impl<C, A: Allocator> Drop for Buffer<'_, C, A> {
      #[inline]
      fn drop(&mut self) {
        // SAFETY: By the contract of `destroy`.
        unsafe { self.0.free_buffer(self.1) }
      }
    }

    let len = mem::take(&mut self.len) as usize;
    let parts = Buffer(self, alloc);
    if mem::needs_drop::<C>() {
      let components = ptr::slice_from_raw_parts_mut(parts.0.start_mut(), len);
      // SAFETY: L1: so many components are initialized, and they are dropped once,
      // because the length is 0 now.
      unsafe { ptr::drop_in_place(components) }
    }
  }

  /// Moves the components of `from` from index `at` on behind the own ones. There must
  /// be room for them. `from` keeps its buffer.
  #[inline]
  fn append(&mut self, from: &mut Self, at: usize) {
    let (len, end) = (self.len as usize, from.len as usize);
    let count = end.checked_sub(at).expect("an index in the label");
    assert!(count <= self.room() - len, "no room in the label");
    // SAFETY: L1, and there is room for `count` components behind `len`. They change
    // owner with the two lengths. No foreign code runs in between.
    unsafe {
      let source = from.start().add(at);
      ptr::copy_nonoverlapping(source, self.start_mut().add(len), count);
    }
    from.len = at as u32;
    self.len = (len + count) as u32;
  }

  /// Moves the first `at` components of `from` behind the own ones, for which there must be
  /// room, and the others to the front of their place.
  #[inline]
  fn append_first(&mut self, from: &mut Self, at: usize) {
    let (len, end) = (self.len as usize, from.len as usize);
    let others = end.checked_sub(at).expect("an index in the label");
    assert!(at <= self.room() - len, "no room in the label");
    // SAFETY: L1, and there is room for `at` components behind `len`. They change owner with
    // the two lengths. The others move within the room that `from` has for all of them, where
    // the two ranges can overlap. No foreign code runs in between.
    unsafe {
      let start = from.start_mut();
      ptr::copy_nonoverlapping(start, self.start_mut().add(len), at);
      ptr::copy(start.add(at), start, others);
    }
    from.len = others as u32;
    self.len = (len + at) as u32;
  }

  /// Swaps the places, with the components there. The mark stays.
  #[inline]
  fn swap_places(&mut self, other: &mut Self) {
    other.set_mark(self.mark());
    mem::swap(self, other);
  }
}

/// Components in hand, in no edge. The allocator frees them if they stay in hand: a
/// clone of that of the trie, or a borrow of it.
pub(crate) struct Label<C, A: Allocator> {
  parts: Parts<C>,
  alloc: A,
}

impl<C, A: Allocator> Label<C, A> {
  pub(super) fn with_room(room: usize, alloc: A) -> Result<Self, NoRoom> {
    let parts = Parts::with_room(room, &alloc)?;
    Ok(Self { parts, alloc })
  }

  /// Goes on in a place with room for so many components. The old one is freed last.
  #[cold]
  #[inline(never)]
  fn resize(&mut self, room: usize) -> Result<(), NoRoom> {
    let mut other = Label::with_room(room, &self.alloc)?;
    other.parts.append(&mut self.parts, 0);
    self.parts.swap_places(&mut other.parts);
    Ok(())
  }

  /// Shrinks a heap buffer whose iterator promised far more than it gave.
  #[cold]
  #[inline(never)]
  fn shrink(&mut self) -> Result<(), NoRoom> {
    let len = self.parts.len();
    if !self.parts.suits(len) {
      self.resize(len)?;
    }
    Ok(())
  }

  /// Grows the label to make room for `first` and stores it.
  #[cold]
  #[inline(never)]
  fn grow(&mut self, room: usize, first: C) -> Result<(), NoRoom> {
    self.resize(2 * room)?;
    self.fill(&mut iter::once(first));
    Ok(())
  }

  pub(super) fn collect(mut components: impl Iterator<Item = C>, alloc: A) -> Result<Self, NoRoom> {
    let mut label = Self::with_room(components.size_hint().0, alloc)?;
    loop {
      label.fill(&mut components);
      let room = label.parts.room();
      if (label.parts.len as usize) < room {
        // The iterator can have promised more than it has given.
        if !label.parts.is_inline() {
          label.shrink()?;
        }
        return Ok(label);
      }
      let Some(component) = components.next() else {
        return Ok(label);
      };
      label.grow(room, component)?;
    }
  }

  /// Takes components until they end or the room does.
  #[inline]
  fn fill(&mut self, components: &mut impl Iterator<Item = C>) {
    let left = self.parts.room() - self.parts.len as usize;
    let start = self.parts.start_mut();
    let len = &mut self.parts.len;
    components.take(left).for_each(|component| {
      // SAFETY: L1: there is room for so many behind the components. Each one counts as
      // soon as it is there, because the iterator can unwind.
      unsafe { start.add(*len as usize).write(component) };
      *len += 1;
    });
  }

  /// Copies these components behind the own ones. There must be room for them.
  #[inline]
  pub(super) fn extend(&mut self, components: &[C])
  where
    C: Clone,
  {
    let (len, count) = (self.parts.len as usize, components.len());
    assert!(count <= self.parts.room() - len, "no room in the label");
    // SAFETY: L1: this is in the label or at its end.
    let end = unsafe { self.parts.start_mut().add(len) };
    if is_byte::<C>() {
      // SAFETY: There is room for `count` bytes, and nobody else has a borrow of it. A
      // copy of a byte is a clone.
      unsafe { ptr::copy_nonoverlapping(components.as_ptr(), end, count) };
      self.parts.len += count as u32;
      return;
    }
    for (i, component) in components.iter().enumerate() {
      let component = component.clone();
      // SAFETY: There is room for `count` components. Each one counts as soon as it is
      // there, because the next clone can unwind.
      unsafe { end.add(i).write(component) };
      self.parts.len += 1;
    }
  }

  /// Copies of these components, with no more room than they need.
  #[inline]
  pub(super) fn copy_of(components: &[C], alloc: A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    if let Some(parts) = Parts::short(components) {
      return Ok(Self { parts, alloc });
    }
    let mut label = Self::with_room(components.len(), alloc)?;
    label.extend(components);
    Ok(label)
  }

  /// A copy of the label of an edge.
  #[inline]
  pub(super) fn copy_of_parts(parts: &Parts<C>, alloc: A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    match parts.copy_short() {
      Some(parts) => Ok(Self { parts, alloc }),
      None => Self::copy_of(parts.as_slice(), alloc),
    }
  }

  /// The same label, that borrows its allocator. `alloc` is that of the trie, and frees
  /// from here on what its clone has given (L2).
  #[inline]
  pub(super) fn lend(self, alloc: &A) -> Label<C, &A>
  where
    A: SharedAllocator,
  {
    let label = ManuallyDrop::new(self);
    // SAFETY: Both fields are moved out once, and `label` is not used any more.
    let (parts, own) = unsafe { (ptr::read(&label.parts), ptr::read(&label.alloc)) };
    // The parts have an owner again before the allocator goes, which can unwind.
    let lent = Label { parts, alloc };
    drop(own);
    lent
  }
}

impl<'a, C, A: Allocator> Label<C, &'a A> {
  #[inline]
  pub(super) const fn empty(alloc: &'a A) -> Self {
    Self {
      parts: Parts::new(),
      alloc,
    }
  }

  /// Moves the components from index `at` on into a new label, leaving `parts` in its place.
  #[inline]
  pub(super) fn take_tail(parts: &mut Parts<C>, at: usize, alloc: &'a A) -> Result<Self, NoRoom> {
    let behind = parts.len().checked_sub(at).expect("an index in the label");
    let mut tail = Self {
      parts: Parts::with_room(behind, alloc)?,
      alloc,
    };
    tail.parts.append(parts, at);
    Ok(tail)
  }

  /// Cuts the components from index `at` on off the label of an edge. Each half lies in the
  /// edge if it fits there. Else the longer one keeps the buffer if that
  /// [`suits`](Parts::suits) it, and who does not keep it gets one of its own size.
  ///
  /// Gives back the second half, and the old buffer if nobody keeps it: as a label without
  /// components. That one is dropped last, since it is foreign code that frees a buffer.
  ///
  /// # Safety
  ///
  /// `alloc` is an allocator of the trie (L2).
  #[inline(never)]
  pub(super) unsafe fn cut_off(
    parts: &mut Parts<C>,
    at: usize,
    alloc: &'a A,
  ) -> Result<(Self, Option<Self>), NoRoom> {
    let behind = parts.len().checked_sub(at).expect("an index in the label");
    if parts.suits(at) {
      return Ok((Self::take_tail(parts, at, alloc)?, None));
    }
    // The first half moves out. A buffer that holds both suits the longer one at most.
    let mut other = Self {
      parts: Parts::with_room(at, alloc)?,
      alloc,
    };
    if parts.suits(behind) {
      other.parts.append_first(parts, at);
      parts.swap_places(&mut other.parts);
      return Ok((other, None));
    }
    let mut tail = Self {
      parts: Parts::with_room(behind, alloc)?,
      alloc,
    };
    tail.parts.append(parts, at);
    other.parts.append(parts, 0);
    parts.swap_places(&mut other.parts);
    Ok((tail, Some(other)))
  }

  /// Exactly the room that [`join`](Self::join) needs for both labels, or none if `up` has
  /// it already.
  #[inline]
  pub(super) fn room_for(
    up: &Parts<C>,
    low: &Parts<C>,
    alloc: &'a A,
  ) -> Result<Option<Self>, NoRoom> {
    let len = up.len() + low.len();
    if len <= up.room() {
      return Ok(None);
    }
    Self::with_room(len, alloc).map(Some)
  }

  /// Moves the components of `low` behind those of `up`, the label of an edge. With a
  /// `room`, all of them go there, and it takes the old place of `up` in exchange.
  ///
  /// # Safety
  ///
  /// The allocator of `room` is one of the trie (L2).
  #[inline]
  pub(super) unsafe fn join(up: &mut Parts<C>, low: &mut Parts<C>, room: Option<&mut Self>) {
    if let Some(room) = room {
      room.parts.append(up, 0);
      up.swap_places(&mut room.parts);
    }
    up.append(low, 0);
  }

  /// The parts, for an edge. Whoever takes them has to free them.
  #[inline]
  pub(super) fn into_parts(self) -> (Parts<C>, &'a A) {
    let label = ManuallyDrop::new(self);
    // SAFETY: The parts are moved out once, and `label` is not used any more.
    (unsafe { ptr::read(&label.parts) }, label.alloc)
  }

  /// The label of an edge that is not in a node any more.
  ///
  /// # Safety
  ///
  /// `alloc` is an allocator of the trie (L2), and `parts` have no other owner.
  #[inline]
  pub(super) unsafe fn from_parts(parts: Parts<C>, alloc: &'a A) -> Self {
    Self { parts, alloc }
  }
}

impl<C, A: Allocator> Deref for Label<C, A> {
  type Target = [C];

  #[inline]
  fn deref(&self) -> &[C] {
    self.parts.as_slice()
  }
}

impl<C, A: Allocator> Drop for Label<C, A> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: L2, and this is the end of the parts.
    unsafe { self.parts.destroy(&self.alloc) }
  }
}
