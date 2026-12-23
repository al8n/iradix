//! What is known about types and bytes only when a generic function is compiled for
//! them.

use core::{any::TypeId, marker::PhantomData, mem};

/// Whether `T` is the type `U`. The compiler decides it: nothing is left at run time.
///
/// `T` may borrow, which `TypeId::of` does not allow. `U` has no lifetime, so an equal
/// id means the very same type, and not one that differs in a lifetime.
#[inline(always)]
pub(super) fn is<T, U: 'static>() -> bool {
  trait Id {
    fn id(&self) -> TypeId
    where
      Self: 'static;
  }

  impl<T> Id for PhantomData<T> {
    #[inline(always)]
    fn id(&self) -> TypeId
    where
      Self: 'static,
    {
      TypeId::of::<T>()
    }
  }

  // This answers most questions. A compiler does not need it, but Miri does: it goes the
  // way below each time.
  if size_of::<T>() != size_of::<U>() || mem::needs_drop::<T>() != mem::needs_drop::<U>() {
    return false;
  }
  let phantom = PhantomData::<T>;
  // SAFETY: This widens the lifetime of a trait object, and only for the call below.
  // The object is a `PhantomData`, so no borrow can be reached through it, and `id`
  // looks at nothing but the type.
  let phantom = unsafe { mem::transmute::<&dyn Id, &(dyn Id + 'static)>(&phantom) };
  phantom.id() == TypeId::of::<U>()
}

/// The length of a list of bytes that [`find`] searches.
pub(super) const LIST: usize = 16;

/// The place of the first `byte` in `list`, or [`LIST`] if it is not there.
///
/// No loop and no branch, whatever is found.
#[inline(always)]
pub(super) fn find(list: &[u8; LIST], byte: u8) -> usize {
  const LOW: u64 = 0x0101_0101_0101_0101;
  let (low, high) = list.split_at(8);
  // The lowest set bit of a word marks its first byte that is equal. Marks above it
  // can be wrong, because a borrow runs upwards.
  let marks = |half: &[u8]| {
    let mut word = [0; 8];
    word.copy_from_slice(half);
    let different = u64::from_le_bytes(word) ^ (LOW * u64::from(byte));
    different.wrapping_sub(LOW) & !different & (LOW << 7)
  };
  let (low, high) = (marks(low), marks(high));
  if low != 0 {
    low.trailing_zeros() as usize / 8
  } else {
    // 64 / 8 for a word without a mark.
    8 + high.trailing_zeros() as usize / 8
  }
}

/// How many of the first `len` bytes of `list` are smaller than `byte`.
///
/// It looks at all 16 bytes and reckons in bytes, so the compiler can do it in one
/// vector.
#[inline(always)]
pub(super) fn rank(list: &[u8; LIST], len: usize, byte: u8) -> usize {
  let len = len.min(LIST) as u8;
  let mut rank = 0;
  for (i, other) in (0..LIST as u8).zip(list) {
    rank += u8::from(i < len) & u8::from(*other < byte);
  }
  usize::from(rank)
}

#[cfg(test)]
mod tests;
