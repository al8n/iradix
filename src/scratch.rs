//! Memory for one scan after the other.

use core::{alloc::Allocator, array};
use std::{alloc::Global, vec::Vec};

/// The memory of a cursor: a path and a key for each of its ends.
pub(crate) type Memory<C, A> = [(Vec<[usize; 5], A>, Vec<C, A>); 2];

/// Memory for one scan after the other, in an allocator of your choice.
///
/// The functions [`scan`](crate::sync::Radix::scan) and
/// [`scan_prefix`](crate::sync::Radix::scan_prefix) of both tries use it. It grows when a
/// trie is deeper or a key is longer than all before, so soon a scan allocates nothing any
/// more.
///
/// # Examples
///
/// ```
/// use iradix::{Scratch, unsync::Radix};
///
/// let mut trie = Radix::new();
/// for (key, value) in [("a", 1), ("ab", 2), ("b", 3)] {
///   trie.insert(key, value);
/// }
///
/// let mut scratch = Scratch::new();
/// let mut scan = trie.scan_prefix("a", &mut scratch)?;
/// while let Some((key, value)) = scan.try_next()? {
///   println!("{key}: {value}");
/// }
/// drop(scan);
///
/// // The same memory once more.
/// let mut scan = trie.scan::<str, _, _>(.., &mut scratch)?;
/// assert_eq!(scan.try_next_back()?, Some(("b", &3)));
/// # Ok::<(), core::alloc::AllocError>(())
/// ```
pub struct Scratch<C, A: Allocator = Global> {
  /// `None` before the first scan and while a scan has it. It stays `None` when a scan
  /// is forgotten or a comparison of its keys panics.
  memory: Option<Memory<C, A>>,
  alloc: A,
}

impl<C> Scratch<C> {
  /// A scratch in the global allocator. This allocates nothing yet.
  #[inline]
  #[must_use]
  pub const fn new() -> Self {
    Self::new_in(Global)
  }
}

impl<C> Default for Scratch<C> {
  #[inline]
  fn default() -> Self {
    Self::new()
  }
}

impl<C, A: Allocator> Scratch<C, A> {
  /// A scratch in the given allocator. This allocates nothing yet.
  #[inline]
  #[must_use]
  pub const fn new_in(alloc: A) -> Self {
    let memory = None;
    Self { memory, alloc }
  }

  #[inline]
  pub(crate) fn take(&mut self) -> Memory<C, A>
  where
    A: Clone,
  {
    let memory = self.memory.take();
    memory.unwrap_or_else(|| new_in(&self.alloc))
  }

  #[inline]
  pub(crate) fn put_back(&mut self, memory: Option<Memory<C, A>>) {
    self.memory = memory;
  }
}

/// Memory that has yet to be allocated.
#[inline]
pub(crate) fn new_in<C, A: Allocator + Clone>(alloc: &A) -> Memory<C, A> {
  array::from_fn(|_| (Vec::new_in(alloc.clone()), Vec::new_in(alloc.clone())))
}
