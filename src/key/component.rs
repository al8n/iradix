use core::{
  alloc::Allocator,
  cmp::Ordering,
  fmt, slice,
  str::{self, Utf8Error},
};
use std::{string::String, vec::Vec};

mod sealed {
  use super::Utf8;

  /// Nobody else can implement [`Component`](super::Component), so its hidden functions
  /// can change. This has the same two implementations.
  pub trait Sealed {}

  impl<C: Ord + Clone> Sealed for C {}
  impl Sealed for Utf8 {}
}

/// A component of a key as a trie stores it.
///
/// Every type that is `Ord + Clone` is one, and so is [`Utf8`], a byte of a string.
/// There is nothing to implement.
///
/// What a trie gives back of a key depends on its components: of [`Utf8`] a [`String`]
/// or a `&str`, of all others a `Vec<C, A>` or a `&[C]`.
pub trait Component: sealed::Sealed + Clone + Eq {
  /// A key that is given back as an own value. A [`String`] is always in the global
  /// allocator, whatever the allocator of the trie is.
  type Key<A: Allocator>;

  /// A key that is lent.
  type View: ?Sized;

  /// Whether [`check`](Component::check) does anything.
  #[doc(hidden)]
  const IS_CHECKED: bool = false;

  /// The order of the components at one place of the keys.
  #[doc(hidden)]
  fn order(&self, other: &Self) -> Ordering;

  /// A key with these components.
  #[doc(hidden)]
  fn to_key<A: Allocator + Clone>(parts: &[Self], alloc: &A) -> Self::Key<A>;

  /// The key with these components, without a copy where the vector is the key.
  #[doc(hidden)]
  fn into_key<A: Allocator>(parts: Vec<Self, A>) -> Self::Key<A>;

  /// These components as a key.
  #[doc(hidden)]
  fn view(parts: &[Self]) -> &Self::View;

  /// Panics if these components are no whole key.
  #[doc(hidden)]
  #[inline]
  fn check(_: &[Self]) {}
}

impl<C: Ord + Clone> Component for C {
  type Key<A: Allocator> = Vec<C, A>;
  type View = [C];

  #[inline]
  fn order(&self, other: &Self) -> Ordering {
    self.cmp(other)
  }

  #[inline]
  fn to_key<A: Allocator + Clone>(parts: &[Self], alloc: &A) -> Vec<C, A> {
    let mut key = Vec::with_capacity_in(parts.len(), alloc.clone());
    key.extend_from_slice(parts);
    key
  }

  #[inline]
  fn into_key<A: Allocator>(parts: Vec<Self, A>) -> Vec<C, A> {
    parts
  }

  #[inline]
  fn view(parts: &[Self]) -> &[C] {
    parts
  }
}

impl Component for Utf8 {
  type Key<A: Allocator> = String;
  type View = str;

  const IS_CHECKED: bool = true;

  #[inline]
  fn order(&self, other: &Self) -> Ordering {
    self.0.cmp(&other.0)
  }

  #[inline]
  fn to_key<A: Allocator + Clone>(parts: &[Self], _: &A) -> String {
    String::from(Self::view(parts))
  }

  #[inline]
  fn into_key<A: Allocator>(parts: Vec<Self, A>) -> String {
    String::from(Self::view(&parts))
  }

  #[inline]
  fn view(parts: &[Self]) -> &str {
    match Self::to_str(parts) {
      Ok(key) => key,
      Err(error) => not_utf8(error),
    }
  }

  #[inline]
  fn check(parts: &[Self]) {
    Self::view(parts);
  }
}

#[cold]
#[inline(never)]
fn not_utf8(error: Utf8Error) -> ! {
  panic!(
    "a key of this trie is not UTF-8: its key type stored `Utf8` components that are no \
     whole string ({error})"
  )
}

/// A byte of a string, which is what `str` and [`String`] keys are made of.
///
/// It keeps a trie of strings apart from one of other bytes: a `Radix<Utf8, V>` takes
/// `&str` keys and gives [`String`]s back, a `Radix<u8, V>` takes `&[u8]` keys and gives
/// `Vec<u8>`s back.
///
/// The bytes of all strings are in the same order as their characters, so a trie of
/// strings is sorted as `str` is. A node can lie inside a character: `é` and `è` have
/// their first byte in common. A key that is stored is always a whole string.
///
/// It is not `Ord`: that is what makes it a [`Component`] of its own kind.
///
/// # Examples
///
/// ```
/// use iradix::Utf8;
///
/// let parts = Utf8::slice("é");
/// assert_eq!(parts.len(), 2);
/// assert_eq!(parts[0].as_byte(), 0xc3);
/// assert_eq!(Utf8::to_str(parts), Ok("é"));
/// // Cut inside the character.
/// assert!(Utf8::to_str(&parts[..1]).is_err());
/// ```
///
/// Other bytes are no key of a trie of strings, nor are numbers or OS strings:
///
/// ```compile_fail,E0271
/// let trie: iradix::unsync::Radix<iradix::Utf8, u32> = Default::default();
/// trie.get(b"bytes");
/// ```
///
/// ```compile_fail,E0271
/// let trie: iradix::unsync::Radix<iradix::Utf8, u32> = Default::default();
/// trie.get(&5u32);
/// ```
///
/// ```compile_fail,E0271
/// let trie: iradix::unsync::Radix<iradix::Utf8, u32> = Default::default();
/// trie.get(std::ffi::OsStr::new("name"));
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Utf8(u8);

impl Utf8 {
  /// One byte of a string.
  #[inline]
  #[must_use]
  pub const fn new(byte: u8) -> Self {
    Self(byte)
  }

  /// The byte.
  #[inline]
  #[must_use]
  pub const fn as_byte(self) -> u8 {
    self.0
  }

  /// All bytes of a string.
  #[inline]
  #[must_use]
  pub const fn slice(string: &str) -> &[Self] {
    let bytes = string.as_bytes();
    // SAFETY: `Utf8` is `repr(transparent)` over `u8`, so a slice of one is a slice of
    // the other, with the same length and the same lifetime.
    unsafe { slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len()) }
  }

  /// The string with these bytes.
  ///
  /// # Errors
  ///
  /// The bytes are not UTF-8, for example because they were cut inside a character.
  #[inline]
  pub const fn to_str(parts: &[Self]) -> Result<&str, Utf8Error> {
    str::from_utf8(Self::as_bytes(parts))
  }

  #[inline]
  pub(crate) const fn as_bytes(parts: &[Self]) -> &[u8] {
    // SAFETY: As in `slice`.
    unsafe { slice::from_raw_parts(parts.as_ptr().cast(), parts.len()) }
  }
}

/// The byte as a character if it is ASCII, else as a number.
impl fmt::Debug for Utf8 {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if self.0.is_ascii() {
      write!(f, "{:?}", char::from(self.0))
    } else {
      write!(f, "{:#04x}", self.0)
    }
  }
}

#[cfg(test)]
mod tests;
