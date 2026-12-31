//! What is known about types and bytes only when a generic function is compiled for
//! them.

use core::{any::TypeId, marker::PhantomData, mem, ptr, slice};

use crate::Utf8;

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

/// Whether components of this type are bytes.
#[inline(always)]
pub(super) fn is_byte<C>() -> bool {
  is::<C, u8>() || is::<C, Utf8>()
}

/// The component, if it is a byte.
#[inline(always)]
pub(super) fn byte<C>(component: &C) -> Option<u8> {
  // SAFETY: `C` is `u8`, or `Utf8`, which is `repr(transparent)` over it.
  is_byte::<C>().then(|| unsafe { ptr::from_ref(component).cast::<u8>().read() })
}

/// The components, if they are bytes.
#[inline(always)]
fn as_bytes<C>(components: &[C]) -> Option<&[u8]> {
  let (start, len) = (components.as_ptr().cast(), components.len());
  // SAFETY: As in `byte`, with the same length and the same lifetime.
  is_byte::<C>().then(|| unsafe { slice::from_raw_parts(start, len) })
}

/// Whether a value of this type lies in the edge that leads to it, and not in a node of
/// its own.
///
/// The list is closed. A type on it has no more than the 8 bytes and the alignment of a
/// `u64`, no destructor, no lifetime and no padding, and a copy of its bits is a clone.
#[inline(always)]
pub(super) fn is_plain<V>() -> bool {
  is::<V, u64>()
    || is::<V, u32>()
    || is::<V, usize>()
    || is::<V, ()>()
    || is::<V, bool>()
    || is::<V, char>()
    || is::<V, u8>()
    || is::<V, u16>()
    || is::<V, i8>()
    || is::<V, i16>()
    || is::<V, i32>()
    || is::<V, i64>()
    || is::<V, isize>()
    || is::<V, f32>()
    || is::<V, f64>()
}

/// A copy of a plain value.
#[inline(always)]
pub(super) fn copy_plain<V>(value: &V) -> V {
  assert!(is_plain::<V>());
  // SAFETY: The type is on the list: a copy of the bits is a clone.
  unsafe { ptr::from_ref(value).read() }
}

/// Whether two plain values are the same bit for bit. So a NaN is the same as itself.
#[inline]
pub(super) fn same_bits<V>(a: &V, b: &V) -> bool {
  fn bytes<V>(value: &V) -> &[u8] {
    assert!(is_plain::<V>());
    // SAFETY: The type is on the list, so it has no padding, and all its bytes are
    // initialized.
    unsafe { slice::from_raw_parts(ptr::from_ref(value).cast(), size_of::<V>()) }
  }

  bytes(a) == bytes(b)
}

/// The number of bytes in a word that is compared at once.
const WORD: usize = 16;

/// Bytes at the front that `a` and `b` have in common.
#[inline(always)]
pub(super) fn common(a: u128, b: u128) -> usize {
  // The first byte of a word is its lowest one. 128 / 8 if all are equal.
  (a ^ b).trailing_zeros() as usize / 8
}

/// The first bytes of `key` from index `at` on, where there must be one still. Behind the
/// end of the key there are zeros. It is 0 for components that are no bytes.
#[inline]
pub(super) fn word<C>(key: &[C], at: usize) -> u128 {
  let Some(key) = as_bytes(key) else {
    return 0;
  };
  let left = &key[at..];
  if let Some(first) = left.first_chunk() {
    return u128::from_le_bytes(*first);
  }
  match key.last_chunk() {
    // The end of the key, without what lies before `at`.
    Some(last) => u128::from_le_bytes(*last) >> (8 * (WORD - left.len())),
    None => short_word(left),
  }
}

/// Whether two component slices are identical byte-for-byte. `None` if they are no bytes.
#[inline]
pub(super) fn same_bytes<C>(a: &[C], b: &[C]) -> Option<bool> {
  Some(as_bytes(a)? == as_bytes(b)?)
}

/// How many components at the front are the same in both. `None` if they are no bytes.
#[inline]
pub(super) fn common_len<C>(a: &[C], b: &[C]) -> Option<usize> {
  let most = a.len().min(b.len());
  let (a, b) = (as_bytes(&a[..most])?, as_bytes(&b[..most])?);
  // Behind the end both have the same zeros.
  for at in (0..most).step_by(WORD) {
    let equal = common(word(a, at), word(b, at));
    if equal < WORD {
      return Some(at + equal);
    }
  }
  Some(most)
}

/// Fewer than 16 bytes, and zeros behind them.
#[cold]
#[inline(never)]
fn short_word(bytes: &[u8]) -> u128 {
  let len = bytes.len();
  // Two pieces have the same bits where they overlap.
  if let (Some(first), Some(last)) = (bytes.first_chunk(), bytes.last_chunk()) {
    let (first, last) = (u64::from_le_bytes(*first), u64::from_le_bytes(*last));
    u128::from(first) | u128::from(last) << (8 * (len - 8))
  } else if let (Some(first), Some(last)) = (bytes.first_chunk(), bytes.last_chunk()) {
    let (first, last) = (u32::from_le_bytes(*first), u32::from_le_bytes(*last));
    u128::from(first) | u128::from(last) << (8 * (len - 4))
  } else {
    let bytes = bytes.iter().rev();
    u128::from(bytes.fold(0, |word, byte| word << 8 | u32::from(*byte)))
  }
}

/// The length of a list of bytes that [`find`] searches.
pub(super) const LIST: usize = 16;

cfg_select! {
  all(
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse2"
  ) => {
    #[cfg(target_arch = "x86")]
    use core::arch::x86 as arch;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64 as arch;

    /// The place of the first `byte` in `list`, or [`LIST`] if it is not there.
    ///
    /// No loop and no branch, whatever is found.
    #[inline(always)]
    pub(super) fn find(list: &[u8; LIST], byte: u8) -> usize {
      // SAFETY: The whole build may use SSE2. The load reads the 16 bytes of `list`, and
      // asks for no alignment.
      let marks = unsafe {
        let list = arch::_mm_loadu_si128(list.as_ptr().cast());
        let is_equal = arch::_mm_cmpeq_epi8(list, arch::_mm_set1_epi8(byte.cast_signed()));
        // One bit for each byte.
        arch::_mm_movemask_epi8(is_equal).cast_unsigned()
      };
      (marks | 1 << LIST).trailing_zeros() as usize
    }
  }
  all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
  ) => {
    use core::arch::aarch64 as arch;

    /// The place of the first `byte` in `list`, or [`LIST`] if it is not there.
    ///
    /// No loop and no branch, whatever is found.
    #[inline(always)]
    pub(super) fn find(list: &[u8; LIST], byte: u8) -> usize {
      // SAFETY: The whole build may use NEON. The load reads the 16 bytes of `list`, and
      // asks for no alignment.
      let marks = unsafe {
        let is_equal = arch::vceqq_u8(arch::vld1q_u8(list.as_ptr()), arch::vdupq_n_u8(byte));
        // Four bits for each byte.
        let nibbles = arch::vshrn_n_u16::<4>(arch::vreinterpretq_u16_u8(is_equal));
        arch::vget_lane_u64::<0>(arch::vreinterpret_u64_u8(nibbles))
      };
      // 64 / 4 without a mark.
      marks.trailing_zeros() as usize / 4
    }
  }
  _ => {
    pub(super) use find_in_words as find;
  }
}

/// `find` for a target without vectors.
#[allow(dead_code, reason = "with vectors only the tests need it")]
#[inline(always)]
pub(super) fn find_in_words(list: &[u8; LIST], byte: u8) -> usize {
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
