use core::{
  alloc::Allocator,
  borrow::Borrow,
  cmp::Ordering,
  ffi::CStr,
  fmt,
  hash::{Hash, Hasher},
  iter::FusedIterator,
  marker::PhantomData,
  ops::Deref,
  ptr,
};

use std::{
  borrow::{Cow, ToOwned},
  boxed::Box,
  rc::Rc,
  string::String,
  vec::Vec,
};

mod component;

pub use component::{Component, Utf8};

/// A key that decomposes into a sequence of components.
///
/// This is the bring-your-own-key seam: a [`Radix`](crate::unsync::Radix) is generic over
/// the *owned component* type, not over a concrete key type. Implementing `RadixKey`
/// for your own key lets it be looked up and stored.
///
/// A walk is **zero-copy**: [`components`](RadixKey::components) yields borrowed
/// [`Component<'_>`](RadixKey::Component)s that borrow directly from the key, and the
/// descent compares each against a stored [`Stored`](RadixKey::Stored) component with
/// [`compare`](RadixKey::compare). The trie uses [`to_stored`](RadixKey::to_stored)
/// when it stores components. See [Allocation](#allocation).
///
/// # Consistency
///
/// [`Stored`](RadixKey::Stored)'s [`Ord`](core::cmp::Ord) orders stored components against
/// each other (the trie keeps children sorted by their owned first component);
/// [`compare`](RadixKey::compare) orders a stored owned component against a walked
/// borrowed one (the descent step). The two **must agree**: for any component `c`,
/// `Self::compare(&Self::to_stored(c.clone()), c)` must be [`Equal`](Ordering::Equal), and
/// `compare` must impose the same total order on owned components as `Stored: Ord`. An
/// inconsistent pair reads a different key than it writes, exactly like an inconsistent
/// [`Ord`](core::cmp::Ord) / [`Hash`](core::hash::Hash) for the standard collections.
///
/// # Allocation
///
/// Walking a built-in key with [`components`](RadixKey::components) allocates
/// nothing. Slices yield references, strings yield references to their bytes, integers
/// yield bytes and paths yield borrowed `std::path::Component` values.
///
/// The allocator of the trie supplies the nodes and their labels. Allocations inside
/// components are separate. For example, a path component is converted to an owned
/// `OsString` when a key is inserted.
///
/// # Determinism
///
/// [`components`](RadixKey::components) **must yield the same sequence on every
/// call** for a given key. A single mutating operation may walk the key more than
/// once. For example, `delete_prefix` checks for a match before unlinking.
/// Varying `components` between calls via interior mutability is a logic
/// error: it can read a different key than it writes, producing wrong results.
/// This is not undefined behavior — it is the same class of contract as an
/// inconsistent [`Ord`](core::cmp::Ord) or [`Hash`](core::hash::Hash) for the
/// standard collections. The same goes for [`as_stored`](RadixKey::as_stored), whose
/// components must be those of `components`. The foundational impls (`[C]`, `Vec<C>`,
/// `str`) satisfy it trivially.
///
/// # Built-in implementations
///
/// Sequence keys `[C]`, `Vec<C, A>`, `Box<[C], A>` and `[C; N]` yield `&C` and store `C`
/// (any [`Component`]). `str` and `String` yield `&Utf8` and store [`Utf8`], the bytes
/// of a string (and alias each other). These byte-addressed types yield `&u8` and store
/// `u8`: `OsStr` / `OsString` / `CStr` / `CString`, and the integer types (`u8`…`u128`,
/// `i8`…`i128`) yield `u8` by value (their big-endian bytes; signed keys flip the sign
/// bit).
///
/// Reference and smart-pointer wrappers `&K`, `&mut K`, `Cow<'_, K>`, `Box<K, A>`,
/// `Rc<K>`, and `Arc<K>` (when `target_has_atomic = "ptr"`) forward directly to
/// `K: RadixKey + ?Sized` (so `Box<str, A>`, `Box<Path, A>`, `Rc<str>`, `Arc<str>`,
/// `Cow<'_, str>`, and nested references work without unwrapping).
///
/// [`BorrowedKey<B, C>`](BorrowedKey) wraps a slice `&[B]` of dereferenceable components
/// (`B: Deref`, such as `&str`, `&[u8]`, `Cow<'_, str>`, `&Path`, `&OsStr`, or `&CStr`)
/// to query and mutate tries storing owned components `C` (`String`, `Box<str>`,
/// `Arc<str>`, `Rc<str>`, `Vec<u8>`, `PathBuf`, `OsString`, `CString`, or custom types)
/// without allocating temporary owned components during walks.
///
/// The integer encoding is injective and order-preserving **only within a single
/// integer type** — across types or widths the bytes collide and mis-order (`0i8`
/// and `128u8` both encode `[0x80]`; `256u16` sorts before `255u8`), so a
/// numeric-keyed trie must be **homogeneous** (one integer type).
///
/// `Path` and `PathBuf` yield borrowed `std::path::Component` values and store `OsString`
/// components. A leading `.` and any `..` are preserved by `Path::components`, so
/// `./a` and `a` are different keys. The key `a/b` is an ancestor of `a/b/c` but
/// not of `a/bc`. The `OsStr` and `Path` families require the `std` feature.
///
/// # Examples
///
/// ```
/// use iradix::RadixKey;
///
/// let key: &[u8] = b"abc";
/// let collected: Vec<u8> = key.components().copied().collect();
/// assert_eq!(collected, b"abc");
///
/// // Importing `RadixKey` does not collide with `ToOwned::to_owned` from the prelude.
/// let owned: Vec<String> = ["a", "b"].into_iter().map(str::to_owned).collect();
/// assert_eq!(owned, ["a", "b"]);
/// ```
pub trait RadixKey {
  /// The borrowed component yielded while walking the key — zero-copy, it borrows
  /// from the key. The descent compares it against a stored [`Stored`](Self::Stored)
  /// component with [`compare`](Self::compare); [`insert`](crate::unsync::Radix::insert)
  /// turns it into its owned form with [`to_stored`](Self::to_stored).
  type Component<'a>: Clone
  where
    Self: 'a;

  /// The owned component that a trie stores: a type that is `Ord + Clone`,
  /// or [`Utf8`]. Its order is that of stored components; it must agree with
  /// [`compare`](Self::compare) (see the trait's *Consistency* section).
  type Stored: Component;

  /// The (nameable) iterator [`components`](Self::components) returns.
  type Iter<'a>: Iterator<Item = Self::Component<'a>>
  where
    Self: 'a;

  /// Returns an iterator over the key's components, in order.
  ///
  /// Each item is a borrowed [`Component<'_>`](Self::Component) — the walk is
  /// zero-copy. Must be deterministic — every call yields the same sequence (see the
  /// trait's *Determinism* section); the trie may walk a key more than once per
  /// operation.
  fn components(&self) -> Self::Iter<'_>;

  /// Turns a walked [`Component`](Self::Component) into the [`Stored`](Self::Stored)
  /// component that a trie stores.
  fn to_stored(c: Self::Component<'_>) -> Self::Stored;

  /// Compares a **stored** [`Stored`](Self::Stored) component against a **walked**
  /// [`Component`](Self::Component) — the descent step. Must be consistent with
  /// [`Stored: Ord`](Self::Stored) (see the trait's *Consistency* section).
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering;

  /// The same components as [`components`](Self::components), if they lie side by side in
  /// their [`Stored`](Self::Stored) form. A trie compares them with whole labels then, and
  /// calls neither `components` nor [`compare`](Self::compare).
  ///
  /// It is `Some` for slices, strings, OS strings and C strings, and what wraps one of
  /// them.
  #[inline]
  fn as_stored(&self) -> Option<&[Self::Stored]> {
    None
  }

  /// Whether every key of this type is a whole string, as `str` is. Then nobody has to
  /// check that [`Utf8`] components are one.
  #[doc(hidden)]
  const IS_TEXT: bool = false;
}

impl<C> RadixKey for [C]
where
  C: Component,
{
  type Component<'a>
    = &'a C
  where
    Self: 'a;
  type Stored = C;
  type Iter<'a>
    = core::slice::Iter<'a, C>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    c.clone()
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.order(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[C]> {
    Some(self)
  }
}

impl<C, A: Allocator> RadixKey for Vec<C, A>
where
  C: Component,
{
  type Component<'a>
    = &'a C
  where
    Self: 'a;
  type Stored = C;
  type Iter<'a>
    = core::slice::Iter<'a, C>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.iter()
  }

  #[inline]
  fn to_stored(c: &C) -> Self::Stored {
    c.clone()
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: &C) -> Ordering {
    owned.order(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[C]> {
    Some(self)
  }
}

/// A string keys on its bytes. They are in the same order as its characters, and a trie
/// gives [`String`]s back.
impl RadixKey for str {
  type Component<'a> = &'a Utf8;
  type Stored = Utf8;
  type Iter<'a> = core::slice::Iter<'a, Utf8>;

  const IS_TEXT: bool = true;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    Utf8::slice(self).iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.order(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[Utf8]> {
    Some(Utf8::slice(self))
  }
}

/// Keys on its bytes, as [`str`] does: both are the same key.
impl RadixKey for String {
  type Component<'a> = &'a Utf8;
  type Stored = Utf8;
  type Iter<'a> = core::slice::Iter<'a, Utf8>;

  const IS_TEXT: bool = true;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    Utf8::slice(self).iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.order(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[Utf8]> {
    Some(Utf8::slice(self))
  }
}

impl<C, const N: usize> RadixKey for [C; N]
where
  C: Component,
{
  type Component<'a>
    = &'a C
  where
    Self: 'a;
  type Stored = C;
  type Iter<'a>
    = core::slice::Iter<'a, C>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    c.clone()
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.order(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[C]> {
    Some(self)
  }
}

impl<K: RadixKey + ?Sized> RadixKey for &K {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

impl<K: RadixKey + ?Sized> RadixKey for &mut K {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

impl<K: RadixKey + ToOwned + ?Sized> RadixKey for Cow<'_, K> {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

impl<K: RadixKey + ?Sized, A: Allocator> RadixKey for Box<K, A> {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

impl<K: RadixKey + ?Sized> RadixKey for Rc<K> {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

#[cfg(target_has_atomic = "ptr")]
impl<K: RadixKey + ?Sized> RadixKey for std::sync::Arc<K> {
  type Component<'a>
    = K::Component<'a>
  where
    Self: 'a;
  type Stored = K::Stored;
  type Iter<'a>
    = K::Iter<'a>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    K::components(self)
  }

  #[inline]
  fn to_stored(c: K::Component<'_>) -> K::Stored {
    K::to_stored(c)
  }

  #[inline]
  fn compare(owned: &K::Stored, walked: K::Component<'_>) -> Ordering {
    K::compare(owned, walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[K::Stored]> {
    K::as_stored(self)
  }

  const IS_TEXT: bool = K::IS_TEXT;
}

/// A C string keys on its bytes, excluding the terminating nul.
impl RadixKey for CStr {
  type Component<'a> = &'a u8;
  type Stored = u8;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.to_bytes().iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.cmp(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[u8]> {
    Some(self.to_bytes())
  }
}

impl RadixKey for std::ffi::CString {
  type Component<'a> = &'a u8;
  type Stored = u8;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.to_bytes().iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.cmp(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[u8]> {
    Some(self.to_bytes())
  }
}

// Integer keys decompose to their big-endian bytes so that, WITHIN a single integer
// type, the trie's component-lexicographic order matches numeric order and the
// encoding is injective (enabling ordered / range queries over numeric keys). Signed
// integers flip the sign bit first, so `… < -1 < 0 < 1 < …` still holds in unsigned
// byte order. The bytes are NOT comparable ACROSS integer types or widths — `0i8` and
// `128u8` both encode as `[0x80]`, and `256u16` sorts before `255u8` — so a
// numeric-keyed trie must be homogeneous (keyed by one integer type). The bytes are
// yielded by value (a walked component is `u8`, not `&u8`) since they live only for the
// duration of the walk.
macro_rules! impl_radixkey_uint {
  ($($t:ty => $n:literal),+ $(,)?) => {$(
    impl RadixKey for $t {
      type Component<'a> = u8;
      type Stored = u8;
      type Iter<'a> = core::array::IntoIter<u8, $n>;

      #[inline]
      fn components(&self) -> Self::Iter<'_> {
        self.to_be_bytes().into_iter()
      }

      #[inline]
      fn to_stored(c: Self::Component<'_>) -> Self::Stored {
        c
      }

      #[inline]
      fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
        owned.cmp(&walked)
      }
    }
  )+};
}

macro_rules! impl_radixkey_int {
  ($($t:ty => $u:ty, $n:literal),+ $(,)?) => {$(
    impl RadixKey for $t {
      type Component<'a> = u8;
      type Stored = u8;
      type Iter<'a> = core::array::IntoIter<u8, $n>;

      #[inline]
      fn components(&self) -> Self::Iter<'_> {
        // `(1 as $u).rotate_right(1)` is the sign-bit mask for this width; XOR
        // flips it so negatives sort below non-negatives in big-endian byte order.
        ((*self as $u) ^ (1 as $u).rotate_right(1))
          .to_be_bytes()
          .into_iter()
      }

      #[inline]
      fn to_stored(c: Self::Component<'_>) -> Self::Stored {
        c
      }

      #[inline]
      fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
        owned.cmp(&walked)
      }
    }
  )+};
}

impl_radixkey_uint!(u8 => 1, u16 => 2, u32 => 4, u64 => 8, u128 => 16);
impl_radixkey_int!(
  i8 => u8, 1,
  i16 => u16, 2,
  i32 => u32, 4,
  i64 => u64, 8,
  i128 => u128, 16,
);

/// An OS string keys on its platform-encoded bytes
/// ([`OsStr::as_encoded_bytes`](std::ffi::OsStr::as_encoded_bytes)). This is
/// byte-addressed, **not** path-component-addressed: for a filesystem path whose
/// *components* form the key, use [`Path`](std::path::Path) (which keys on
/// `OsString` segments).
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
impl RadixKey for std::ffi::OsStr {
  type Component<'a> = &'a u8;
  type Stored = u8;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.as_encoded_bytes().iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.cmp(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[u8]> {
    Some(self.as_encoded_bytes())
  }
}

#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
impl RadixKey for std::ffi::OsString {
  type Component<'a> = &'a u8;
  type Stored = u8;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    self.as_os_str().as_encoded_bytes().iter()
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    *c
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.cmp(walked)
  }

  #[inline]
  fn as_stored(&self) -> Option<&[u8]> {
    Some(self.as_os_str().as_encoded_bytes())
  }
}

/// A path keys on its **components** — the walk yields borrowed
/// [`std::path::Component`]s (via [`Path::components`](std::path::Path::components), so
/// it follows that method's normalization: redundant separators and *interior* `.` are
/// dropped, but a **leading** `.` yields a `CurDir` component and `..` a `ParentDir`
/// component, both preserved — so `./a` and `a`, or `a/../b` and `b`, are DIFFERENT
/// keys). Unlike a byte key, `a/b` is an ancestor of `a/b/c` but **not** of `a/bc`.
///
/// The **walk is allocation-free**. The trie stores each component as an
/// [`OsString`](std::ffi::OsString) (a [`std::path::Component`] cannot be reconstructed
/// from owned storage). Converting a component via [`to_stored`](RadixKey::to_stored)
/// creates an `OsString`. Stored components are ordered by
/// `OsString`'s [`Ord`](core::cmp::Ord), and [`compare`](RadixKey::compare) bridges a
/// stored `OsString` and a walked `Component` through their common
/// [`OsStr`](std::ffi::OsStr) — the two agree.
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
impl RadixKey for std::path::Path {
  type Component<'a> = std::path::Component<'a>;
  type Stored = std::ffi::OsString;
  type Iter<'a> = std::path::Components<'a>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    std::path::Path::components(self)
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    c.as_os_str().to_os_string()
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.as_os_str().cmp(walked.as_os_str())
  }
}

/// Keys on its `OsString` path components, exactly like [`Path`](std::path::Path);
/// its walk is allocation-free.
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
impl RadixKey for std::path::PathBuf {
  type Component<'a> = std::path::Component<'a>;
  type Stored = std::ffi::OsString;
  type Iter<'a> = std::path::Components<'a>;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    std::path::Path::components(self)
  }

  #[inline]
  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    c.as_os_str().to_os_string()
  }

  #[inline]
  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> Ordering {
    owned.as_os_str().cmp(walked.as_os_str())
  }
}

/// A zero-copy key adapter over a slice of borrowed or dereferenceable components.
///
/// A trie keyed on owned components — such as `Radix<String, V>`, `Radix<Box<str>, V>`,
/// `Radix<Arc<str>, V>`, `Radix<Vec<u8>, V>`, or `Radix<PathBuf, V>` — cannot be queried
/// directly with `&[&str]` because `&str` is not the trie's owned component type `C`.
/// Wrapping a component slice with [`BorrowedKey::new`] lets every read, prefix query,
/// removal, and mutation accept borrowed components without allocating temporary owned
/// components on lookups; `C` is inferred from the trie at the call site.
///
/// Any element type `B: Deref` works — `&str`, `&[u8]`, `&Path`, `&OsStr`, `&CStr`,
/// `Cow<'_, str>`, `Arc<str>`, `Box<str>`, `String`, or a custom wrapper — against any
/// owned component `C: Borrow<B::Target> + for<'b> From<&'b B::Target> + Ord + Clone`.
///
/// # Consistency
///
/// Because [`RadixKey::compare`] bridges stored `C` values against walked `&B::Target`
/// components via [`Borrow<B::Target>`](Borrow), `C`'s [`Ord`] implementation must agree
/// with `B::Target`'s [`Ord`] implementation through [`Borrow`], and
/// `C::from(c).borrow()` must compare [`Ordering::Equal`] to `c` (the same contract as
/// `std::collections`). In addition, `B::deref` must be deterministic across repeated
/// walks per [`RadixKey`]'s determinism contract.
///
/// # Examples
///
/// ```
/// use iradix::{BorrowedKey, unsync::Radix};
///
/// let mut trie: Radix<String, u32> = Radix::new();
/// trie.insert(BorrowedKey::new(&["api", "v1", "users"]), 1);
/// trie.insert(BorrowedKey::new(&["api", "v1"]), 2);
///
/// assert_eq!(trie.get(BorrowedKey::new(&["api", "v1", "users"])), Some(&1));
/// assert_eq!(
///   trie.get_ancestor(BorrowedKey::new(&["api", "v1", "posts"])),
///   Some(&2)
/// );
/// ```
#[repr(transparent)]
pub struct BorrowedKey<B, C> {
  _owned: PhantomData<fn() -> C>,
  components: [B],
}

impl<B, C> BorrowedKey<B, C> {
  /// Wraps a slice of components as a [`BorrowedKey`] without allocating.
  #[inline]
  #[must_use]
  pub const fn new(components: &[B]) -> &Self {
    // SAFETY: `BorrowedKey<B, C>` is `#[repr(transparent)]` over `[B]` with a
    // 1-ZST `PhantomData<fn() -> C>` field, so `[B]` and `Self` share identical
    // layout, alignment, and slice-length pointer metadata.
    unsafe { &*(ptr::from_ref(components) as *const Self) }
  }

  /// Returns the underlying component slice.
  #[inline]
  #[must_use]
  pub const fn as_slice(&self) -> &[B] {
    &self.components
  }

  /// Returns the number of components in this key.
  #[inline]
  #[must_use]
  pub const fn len(&self) -> usize {
    self.components.len()
  }

  /// Returns `true` if this key has no components.
  #[inline]
  #[must_use]
  pub const fn is_empty(&self) -> bool {
    self.components.is_empty()
  }
}

impl<B: fmt::Debug, C> fmt::Debug for BorrowedKey<B, C> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("BorrowedKey")
      .field(&self.as_slice())
      .finish()
  }
}

impl<B: PartialEq, C> PartialEq for BorrowedKey<B, C> {
  #[inline]
  fn eq(&self, other: &Self) -> bool {
    self.components == other.components
  }
}

impl<B: Eq, C> Eq for BorrowedKey<B, C> {}

impl<B: PartialOrd, C> PartialOrd for BorrowedKey<B, C> {
  #[inline]
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    self.components.partial_cmp(&other.components)
  }
}

impl<B: Ord, C> Ord for BorrowedKey<B, C> {
  #[inline]
  fn cmp(&self, other: &Self) -> Ordering {
    self.components.cmp(&other.components)
  }
}

impl<B: Hash, C> Hash for BorrowedKey<B, C> {
  #[inline]
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.components.hash(state);
  }
}

impl<B, C> AsRef<[B]> for BorrowedKey<B, C> {
  #[inline]
  fn as_ref(&self) -> &[B] {
    &self.components
  }
}

impl<'a, B, C> From<&'a [B]> for &'a BorrowedKey<B, C> {
  #[inline]
  fn from(components: &'a [B]) -> Self {
    BorrowedKey::new(components)
  }
}

impl<B, C> Default for &BorrowedKey<B, C> {
  #[inline]
  fn default() -> Self {
    BorrowedKey::new(&[])
  }
}

/// Iterator over borrowed component targets yielded by [`BorrowedKey`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct BorrowedKeyIter<'a, B>(&'a [B]);

impl<'a, B> BorrowedKeyIter<'a, B> {
  /// Returns the remaining unyielded component slice.
  #[inline]
  #[must_use]
  pub const fn as_slice(&self) -> &'a [B] {
    self.0
  }
}

impl<B> Clone for BorrowedKeyIter<'_, B> {
  #[inline]
  fn clone(&self) -> Self {
    Self(self.0)
  }
}

impl<B: fmt::Debug> fmt::Debug for BorrowedKeyIter<'_, B> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("BorrowedKeyIter")
      .field(&self.as_slice())
      .finish()
  }
}

impl<'a, B> Iterator for BorrowedKeyIter<'a, B>
where
  B: Deref,
{
  type Item = &'a B::Target;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    let (first, rest) = self.0.split_first()?;
    self.0 = rest;
    Some(first.deref())
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    let len = self.0.len();
    (len, Some(len))
  }

  #[inline]
  fn count(self) -> usize {
    self.0.len()
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }

  #[inline]
  fn nth(&mut self, n: usize) -> Option<Self::Item> {
    if n >= self.0.len() {
      self.0 = &[];
      return None;
    }
    let (item, rest) = self.0[n..].split_first()?;
    self.0 = rest;
    Some(item.deref())
  }

  #[inline]
  fn fold<Acc, F>(self, init: Acc, mut f: F) -> Acc
  where
    F: FnMut(Acc, Self::Item) -> Acc,
  {
    self
      .0
      .iter()
      .fold(init, move |acc, item| f(acc, item.deref()))
  }
}

impl<B> DoubleEndedIterator for BorrowedKeyIter<'_, B>
where
  B: Deref,
{
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    let (last, rest) = self.0.split_last()?;
    self.0 = rest;
    Some(last.deref())
  }

  #[inline]
  fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
    if n >= self.0.len() {
      self.0 = &[];
      return None;
    }
    let idx = self.0.len() - 1 - n;
    let (rest, tail) = self.0.split_at(idx);
    self.0 = rest;
    Some(tail[0].deref())
  }

  #[inline]
  fn rfold<Acc, F>(self, init: Acc, mut f: F) -> Acc
  where
    F: FnMut(Acc, Self::Item) -> Acc,
  {
    self
      .0
      .iter()
      .rfold(init, move |acc, item| f(acc, item.deref()))
  }
}

impl<B> ExactSizeIterator for BorrowedKeyIter<'_, B>
where
  B: Deref,
{
  #[inline]
  fn len(&self) -> usize {
    self.0.len()
  }
}

impl<B> FusedIterator for BorrowedKeyIter<'_, B> where B: Deref {}

impl<B, C> RadixKey for BorrowedKey<B, C>
where
  B: Deref,
  B::Target: Ord,
  C: Borrow<B::Target> + for<'b> From<&'b B::Target> + Ord + Clone,
{
  type Component<'a>
    = &'a B::Target
  where
    Self: 'a;
  type Stored = C;
  type Iter<'a>
    = BorrowedKeyIter<'a, B>
  where
    Self: 'a;

  #[inline]
  fn components(&self) -> Self::Iter<'_> {
    BorrowedKeyIter(&self.components)
  }

  #[inline]
  fn to_stored(c: &B::Target) -> C {
    C::from(c)
  }

  #[inline]
  fn compare(owned: &C, walked: &B::Target) -> Ordering {
    Borrow::<B::Target>::borrow(owned).cmp(walked)
  }
}

#[cfg(test)]
mod tests;
