//! The thread-safe (`Send + Sync`) face.
//!
//! [`Radix`] counts the links to its nodes with atomics. A trie and its snapshots are
//! `Send + Sync` when `C`, `V` and the allocator `A` are all `Send + Sync`.
//!
//! Edit a trie in place, or leave a version as it is and edit a [`Txn`] of it, which
//! [`commit`](Txn::commit)s into the next version. This mirrors go-immutable-radix's
//! `Tree` / `Txn` split.
//!
//! For a trie that never shares a snapshot across threads, prefer the cheaper non-atomic
//! [`crate::unsync`], which has the same functions, but no [`txn`](Radix::txn).
//!
//! # Examples
//!
//! ```
//! use iradix::sync::Radix;
//!
//! // Edits in place. No edit reaches a clone.
//! let mut trie: Radix<u8, u32> = Radix::new();
//! trie.insert(b"abc", 1);
//! let first = trie.clone();
//! trie.insert(b"abd", 2);
//! assert_eq!((first.len(), trie.len()), (1, 2));
//!
//! // The next version of one that others may hold.
//! let mut txn = first.txn();
//! txn.insert(b"b", 3);
//! let next = txn.commit();
//! assert_eq!((first.len(), next.len()), (1, 2));
//! ```
//!
//! # Lock-free sharing
//!
//! `iradix` ships no built-in concurrent holder. Because a clone of a [`Radix`] is an
//! `O(1)` snapshot, you publish new versions yourself — typically through an
//! `arc_swap::ArcSwap<`[`Radix`]`<…>>`: readers `load` a wait-free snapshot, and a writer
//! opens a [`Txn`], commits it into the next `Radix`, and publishes it with a
//! compare-and-swap retry loop. See `examples/sync.rs`.

use core::{
  alloc::Allocator,
  ops::{Deref, DerefMut},
};
use std::alloc::Global;

use crate::{SharedAllocator, node::ArcKind as Kind};

#[path = "../face.rs"]
#[allow(clippy::duplicate_mod, reason = "both faces are the same source")]
mod face;

pub use face::*;

impl<C, V, A: SharedAllocator> Radix<C, V, A> {
  /// Opens a [`Txn`]: a clone of this trie, to be edited and then
  /// [`commit`](Txn::commit)ted as its next version. No edit reaches this trie.
  #[inline]
  #[must_use = "a Txn is an owned working copy with no effect until commit"]
  pub fn txn(&self) -> Txn<C, V, A> {
    Txn(self.clone())
  }
}

/// The next version of a [`Radix`] while it is edited — go-immutable-radix's `Txn`.
///
/// It has all functions of a `Radix`, which is what it holds: an `O(1)` clone of the trie
/// that it was opened from ([`Radix::txn`]), or a trie of your own ([`From`]). Reads see
/// the edits. [`commit`](Txn::commit) makes the next version of it. The trie that it was
/// opened from never changes, and dropping a transaction discards its edits.
///
/// # Examples
///
/// ```
/// use iradix::sync::Radix;
///
/// let base: Radix<u8, u32> = Radix::new();
/// let mut txn = base.txn();
/// txn.insert(b"a", 1);
/// txn.insert(b"ab", 2);
/// assert_eq!(txn.get(b"a"), Some(&1)); // read-your-writes
/// let tree = txn.commit();
/// assert_eq!(tree.len(), 2);
/// assert_eq!(base.len(), 0); // the source tree never changed
/// ```
pub struct Txn<C, V, A: Allocator = Global>(Radix<C, V, A>);

impl<C, V, A: Allocator> Txn<C, V, A> {
  /// Consumes the transaction and returns the trie with all of its edits. Nothing is
  /// published: whoever shares versions makes the returned trie the live one, or drops
  /// it.
  #[inline]
  #[must_use = "returns the new tree holding the committed edits"]
  pub fn commit(self) -> Radix<C, V, A> {
    self.0
  }
}

/// A clone is a snapshot of the edits up to now.
impl<C, V, A: SharedAllocator> Clone for Txn<C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self(self.0.clone())
  }
}

/// Takes the trie itself. Nothing is shared with it, so nothing has to be copied.
impl<C, V, A: Allocator> From<Radix<C, V, A>> for Txn<C, V, A> {
  #[inline]
  fn from(trie: Radix<C, V, A>) -> Self {
    Self(trie)
  }
}

impl<C, V, A: Allocator> Deref for Txn<C, V, A> {
  type Target = Radix<C, V, A>;

  #[inline]
  fn deref(&self) -> &Radix<C, V, A> {
    &self.0
  }
}

impl<C, V, A: Allocator> DerefMut for Txn<C, V, A> {
  #[inline]
  fn deref_mut(&mut self) -> &mut Radix<C, V, A> {
    &mut self.0
  }
}

#[cfg(test)]
mod tests;
