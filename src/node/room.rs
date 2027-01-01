//! When the allocator has no room.

use core::{
  alloc::{AllocError, Allocator, Layout},
  mem,
};
use std::{alloc::handle_alloc_error, vec::Vec};

/// The allocator had no room for this layout. Nothing has changed.
#[derive(Debug)]
pub(crate) struct NoRoom(Layout);

impl NoRoom {
  #[inline]
  pub(super) const fn new(layout: Layout) -> Self {
    Self(layout)
  }

  /// For `more` items behind so many others.
  #[cold]
  fn for_items<T>(len: usize, more: usize) -> Self {
    let len = len.saturating_add(more);
    Self(Layout::array::<T>(len).expect("capacity overflow"))
  }
}

impl From<NoRoom> for AllocError {
  #[inline]
  fn from(_: NoRoom) -> Self {
    Self
  }
}

/// For the functions that do not report a full allocator.
#[inline]
pub(crate) fn or_abort<T>(result: Result<T, NoRoom>) -> T {
  match result {
    Ok(value) => value,
    Err(NoRoom(layout)) => handle_alloc_error(layout),
  }
}

/// What `make` gives, for an edit that has no way back any more. So the process ends if there
/// is no room, and also if `make` unwinds or [`handle_alloc_error`] does.
pub(super) fn make_or_abort<T>(make: impl FnOnce() -> Result<T, NoRoom>) -> T {
  /// A panic in a drop that runs because of another one ends the process.
  struct NoWayBack;

  impl Drop for NoWayBack {
    fn drop(&mut self) {
      panic!("an edit cannot be finished");
    }
  }

  let no_way_back = NoWayBack;
  let made = or_abort(make());
  mem::forget(no_way_back);
  made
}

/// An empty vector in the memory of another one, whose items have the same layout.
#[inline]
pub(super) fn reuse<T, U, A: Allocator>(mut vec: Vec<T, A>) -> Vec<U, A> {
  const { assert!(size_of::<T>() == size_of::<U>() && align_of::<T>() == align_of::<U>()) };
  vec.clear();
  let (start, _, room, alloc) = vec.into_parts_with_allocator();
  // SAFETY: The memory holds no item. It has come from this allocator with the layout of
  // `room` items, which is the same for both types.
  unsafe { Vec::from_parts_in(start.cast(), 0, room, alloc) }
}

/// Makes room for `more` items, and for some that come later.
///
/// Unlike `reserve`, `try_reserve` is a call also when there is room. So this looks
/// first.
#[inline]
pub(super) fn reserve<T, A: Allocator>(vec: &mut Vec<T, A>, more: usize) -> Result<(), NoRoom> {
  if more <= vec.capacity() - vec.len() {
    return Ok(());
  }
  grow(vec, more)
}

#[cold]
fn grow<T, A: Allocator>(vec: &mut Vec<T, A>, more: usize) -> Result<(), NoRoom> {
  match vec.try_reserve(more) {
    Ok(()) => Ok(()),
    Err(_) => Err(NoRoom::for_items::<T>(vec.len(), more)),
  }
}

/// Makes room for `more` items and no others.
#[inline]
pub(super) fn reserve_exact<T, A: Allocator>(
  vec: &mut Vec<T, A>,
  more: usize,
) -> Result<(), NoRoom> {
  if more <= vec.capacity() - vec.len() {
    return Ok(());
  }
  match vec.try_reserve_exact(more) {
    Ok(()) => Ok(()),
    Err(_) => Err(NoRoom::for_items::<T>(vec.len(), more)),
  }
}
