//! When the allocator has no room.

use core::alloc::{AllocError, Allocator, Layout};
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
