//! The trie as its users see it. This file is a module of [`crate::sync`] and once more of
//! [`crate::unsync`], which say with `Kind` how the links to a node are counted.

use std::{alloc::Global, vec::Vec};

use core::{
  alloc::{AllocError, Allocator},
  fmt,
  iter::FusedIterator,
  ops::{Bound, RangeBounds},
};

use super::Kind;
use crate::{
  Component, RadixKey, SharedAllocator,
  node::{
    DebugIter, ExactRevValueIter, ExactValueIter, IterWalk, RangeIter, RevRangeIter, RevValueIter,
    Root, SliceIter, SliceWalk, ValueIter, collect_in, materialize_bound, or_abort,
  },
};

/// Calls a function of the trie with the walk that fits the key.
macro_rules! with_walk {
  ($key:ident, |$walk:ident| $call:expr) => {
    match $key.as_owned() {
      Some(components) => {
        let $walk = SliceWalk::new(components);
        $call
      }
      None => {
        let $walk = IterWalk::new($key);
        $call
      }
    }
  };
}

/// [`with_walk`] for a key that will be stored. Panics if a string trie could not give it
/// back.
macro_rules! with_new_key {
  ($key:ident, |$walk:ident| $call:expr) => {
    match $key.as_owned() {
      Some(components) => {
        if !K::IS_TEXT {
          C::check(components);
        }
        let $walk = SliceWalk::new(components);
        $call
      }
      None if C::IS_CHECKED => {
        // What is checked is what is stored, also if the key is another one the next time.
        let components: Vec<C> = $key.components().map(K::to_owned).collect();
        C::check(&components);
        let $walk = SliceWalk::new(&components);
        $call
      }
      None => {
        let $walk = IterWalk::new($key);
        $call
      }
    }
  };
}

/// An entry with its key as it is given back.
#[inline]
fn entry<C: Component, V, A: Allocator>((key, value): (Vec<C, A>, &V)) -> (C::Key<A>, &V) {
  (C::into_key(key), value)
}

/// A generic, persistent (copy-on-write) radix trie.
///
/// Keys decompose into stored components `C` via [`RadixKey`]. The allocator
/// `A` defaults to `Global`. [`Radix::new_in`] selects the allocator for nodes,
/// labels, traversal state, reconstructed keys and drained values. Edits and
/// snapshots require `A:` [`SharedAllocator`], and reads that allocate a buffer
/// `A: Clone`. Exact lookups and longest-prefix matches only borrow the trie.
///
/// A [`clone`](Clone::clone) is a snapshot: it is `O(1)`, shares all nodes with the
/// original, and no later edit reaches it. An edit takes `&mut self`. It changes in place
/// what is shared with nobody, and copies what a snapshot shares: no more than the nodes
/// from the root to the place of the change. So a batch of edits is simply a sequence of
/// calls. The cost of a snapshot includes cloning the allocator.
///
/// # Bounds
///
/// The struct itself puts no bound on `C`. All functions with a key ask for
/// `C: Component`, which every `Ord + Clone` type is, and edits for `V: Clone`. Reads
/// return `&V`, and keys as `Vec<C, A>`, or as [`String`](std::string::String) where
/// `C` is [`Utf8`](crate::Utf8).
pub struct Radix<C, V, A: Allocator = Global> {
  inner: Root<Kind, C, V, A>,
}

// O(1) clone — no `V: Clone` (the pointer is bumped, values are not touched).
impl<C, V, A: SharedAllocator> Clone for Radix<C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C, V> Default for Radix<C, V, Global> {
  #[inline]
  fn default() -> Self {
    Self::new()
  }
}

impl<C, V> Radix<C, V, Global> {
  /// Creates an empty trie using the global allocator.
  #[inline]
  pub const fn new() -> Self {
    Self::new_in(Global)
  }
}

impl<C, V, A: Allocator> Radix<C, V, A> {
  /// Creates an empty trie with the given allocator. Storage is allocated on first insertion.
  ///
  /// It has to be a [`SharedAllocator`], because the trie frees with one clone of it what
  /// another one has given. Every allocator can be used by reference, as in
  /// `Radix::new_in(&arena)`. The trait has an [example](SharedAllocator#examples) of that.
  #[inline]
  pub const fn new_in(alloc: A) -> Self
  where
    A: SharedAllocator,
  {
    Self {
      inner: Root::new_in(alloc),
    }
  }

  /// Returns the allocator used by this trie and its returned buffers.
  #[inline]
  pub const fn allocator(&self) -> &A {
    self.inner.allocator()
  }

  /// Returns the number of values stored in the trie.
  #[inline]
  pub const fn len(&self) -> usize {
    self.inner.len()
  }

  /// Returns `true` if the trie holds no values.
  #[inline]
  pub const fn is_empty(&self) -> bool {
    self.inner.is_empty()
  }

  /// Removes every value, resetting the trie to empty.
  #[inline]
  pub fn clear(&mut self) {
    self.inner.clear();
  }
}

impl<C, V, A: Allocator> Radix<C, V, A>
where
  C: Component,
{
  /// Returns a reference to the value stored at exactly `key`, if any.
  ///
  /// The key is walked lazily over its components; the walk is **allocation-free** for
  /// every built-in key, including `Path`. See the [`RadixKey`] allocation contract.
  #[inline]
  pub fn get<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.get(walk))
  }

  /// Returns `true` if a value is stored at exactly `key`.
  #[inline]
  pub fn contains<K>(&self, key: &K) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.get(key).is_some()
  }

  /// Returns the value of the deepest stored key that is a prefix of `key`,
  /// **inclusive** of an exact match (longest-prefix match).
  #[inline]
  pub fn get_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.ancestor(walk, true))
  }

  /// Returns the value of the deepest stored key that is a *strict* prefix of
  /// `key` (excludes an exact match).
  #[inline]
  pub fn strict_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.ancestor(walk, false))
  }

  /// Returns `true` if any stored key is a prefix of `key` (inclusive).
  #[inline]
  pub fn has_ancestor<K>(&self, key: &K) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.get_ancestor(key).is_some()
  }
}

impl<C: Component, V, A: Allocator + Clone> Radix<C, V, A> {
  /// Iterates `(key, value)` for every entry in the trie, in ascending key order,
  /// reconstructing each key as a `Vec` of its components.
  #[inline]
  pub fn iter(&self) -> Range<'_, C, V, A> {
    Range {
      inner: self.inner.range(Bound::Unbounded, Bound::Unbounded),
    }
  }

  /// Iterates every key in the trie, in ascending key order, reconstructing each
  /// key as a `Vec` of its components.
  #[inline]
  pub fn keys(&self) -> Keys<'_, C, V, A> {
    Keys { inner: self.iter() }
  }

  /// Iterates references to every value in the trie, in key order.
  #[inline]
  pub fn values(&self) -> Values<'_, C, V, A> {
    Values {
      inner: self.inner.values(),
    }
  }

  /// Iterates references to the values of every stored key that is a prefix of
  /// `key`, **inclusive** of an exact match (root-to-`key` path).
  #[inline]
  pub fn ancestors<K>(&self, key: &K) -> Ancestors<'_, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ancestors {
      inner: with_walk!(key, |walk| self.inner.ancestors(walk)),
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`
  /// (stored keys that strictly extend `key`; the value at `key` is excluded).
  #[inline]
  pub fn descendants<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Descendants {
      inner: with_walk!(key, |walk| self.inner.descendants(walk)),
    }
  }

  /// Returns the smallest key (component lexicographic order) and its value, or
  /// `None` if the trie is empty.
  #[inline]
  pub fn minimum(&self) -> Option<(C::Key<A>, &V)> {
    self.inner.minimum().map(entry)
  }

  /// Returns the largest key (component lexicographic order) and its value, or
  /// `None` if the trie is empty.
  #[inline]
  pub fn maximum(&self) -> Option<(C::Key<A>, &V)> {
    self.inner.maximum().map(entry)
  }

  /// Iterates references to every value in the trie, in **reverse** key order
  /// (the mirror of [`values`](Radix::values)).
  #[inline]
  pub fn values_rev(&self) -> RevValues<'_, C, V, A> {
    RevValues {
      inner: self.inner.values_rev(),
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// **reverse** key order (the mirror of [`descendants`](Radix::descendants)).
  #[inline]
  pub fn descendants_rev<K>(&self, key: &K) -> RevDescendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    RevDescendants {
      inner: with_walk!(key, |walk| self.inner.descendants_rev(walk)),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `range`, in
  /// ascending key order, reconstructing each key as a `Vec` of its components.
  ///
  /// Every [`Bound`] combination is honored on both ends:
  /// `Included`/`Excluded`/`Unbounded`.
  #[inline]
  pub fn range<K, R>(&self, range: R) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    R: RangeBounds<K>,
  {
    Range {
      inner: self.inner.range(
        materialize_bound(range.start_bound(), self.allocator()),
        materialize_bound(range.end_bound(), self.allocator()),
      ),
    }
  }

  /// Returns a forward cursor positioned at the first entry whose key is `>= key`,
  /// then ascending (go-immutable-radix's `SeekLowerBound`). Equivalent to
  /// [`range(key..)`](Radix::range), exposed under its own name for parity.
  #[inline]
  pub fn seek_lower_bound<K>(&self, key: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    let lower: Vec<C, A> = collect_in(key.components().map(K::to_owned), self.allocator().clone());
    Range {
      inner: self.inner.range(Bound::Included(lower), Bound::Unbounded),
    }
  }

  /// Iterates references to the values of every descendant of `key`, **including
  /// the value at `key` itself** — the node-inclusive form of
  /// [`descendants`](Radix::descendants) (go-immutable-radix's `WalkPrefix`).
  #[inline]
  pub fn descendants_inclusive<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Descendants {
      inner: with_walk!(key, |walk| self.inner.descendants_inclusive(walk)),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `range`, in
  /// **descending** key order — the reverse of [`range`](Radix::range).
  #[inline]
  pub fn range_rev<K, R>(&self, range: R) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    R: RangeBounds<K>,
  {
    RevRange {
      inner: self.inner.rev_range(
        materialize_bound(range.start_bound(), self.allocator()),
        materialize_bound(range.end_bound(), self.allocator()),
      ),
    }
  }

  /// Returns a **reverse** cursor positioned at the last entry whose key is
  /// `<= key`, then descending (go-immutable-radix's `SeekReverseLowerBound`).
  /// Equivalent to [`range_rev(..=key)`](Radix::range_rev), exposed under its own
  /// name for parity with [`seek_lower_bound`](Radix::seek_lower_bound).
  #[inline]
  pub fn seek_reverse_lower_bound<K>(&self, key: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    let upper: Vec<C, A> = collect_in(key.components().map(K::to_owned), self.allocator().clone());
    RevRange {
      inner: self
        .inner
        .rev_range(Bound::Unbounded, Bound::Included(upper)),
    }
  }

  /// Iterates `(key, value)` for every entry having `prefix` as a prefix, **including
  /// the value at `prefix` itself**, ascending — go-immutable-radix's `WalkPrefix`;
  /// the key-carrying form of [`descendants_inclusive`](Radix::descendants_inclusive).
  #[inline]
  pub fn walk_prefix<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Range {
      inner: with_walk!(prefix, |walk| self.inner.prefix_entries(walk, true)),
    }
  }

  /// The descending form of [`walk_prefix`](Radix::walk_prefix).
  #[inline]
  pub fn walk_prefix_rev<K>(&self, prefix: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    RevRange {
      inner: with_walk!(prefix, |walk| self.inner.prefix_entries_rev(walk, true)),
    }
  }

  /// Iterates `(key, value)` for every *strict* descendant of `prefix`, ascending —
  /// the key-carrying form of [`descendants`](Radix::descendants).
  #[inline]
  pub fn walk_prefix_strict<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Range {
      inner: with_walk!(prefix, |walk| self.inner.prefix_entries(walk, false)),
    }
  }

  /// The descending form of [`walk_prefix_strict`](Radix::walk_prefix_strict).
  #[inline]
  pub fn walk_prefix_strict_rev<K>(&self, prefix: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    RevRange {
      inner: with_walk!(prefix, |walk| self.inner.prefix_entries_rev(walk, false)),
    }
  }

  /// Iterates `(key, value)` for every stored key that is a prefix of `key`
  /// (inclusive), in root-to-`key` order — go-immutable-radix's `WalkPath`; the
  /// key-carrying form of [`ancestors`](Radix::ancestors).
  #[inline]
  pub fn walk_path<K>(&self, key: &K) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    PathEntries::new(with_walk!(key, |walk| self.inner.ancestor_entries(walk)))
  }

  /// The reverse (`key`-to-root) form of [`walk_path`](Radix::walk_path).
  #[inline]
  pub fn walk_path_rev<K>(&self, key: &K) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    let mut entries = with_walk!(key, |walk| self.inner.ancestor_entries(walk));
    entries.reverse();
    PathEntries::new(entries)
  }
}

impl<'a, C, V, A> IntoIterator for &'a Radix<C, V, A>
where
  C: Component,
  A: Allocator + Clone,
{
  type Item = (C::Key<A>, &'a V);
  type IntoIter = Range<'a, C, V, A>;

  #[inline]
  fn into_iter(self) -> Self::IntoIter {
    self.iter()
  }
}

/// Only for keys that are a `Vec` of components: an item for any [`RadixKey`] would have
/// to name an associated type. [`insert`](Radix::insert) takes them all.
impl<C, V> FromIterator<(Vec<C>, V)> for Radix<C, V, Global>
where
  C: Component,
  V: Clone,
{
  fn from_iter<T: IntoIterator<Item = (Vec<C>, V)>>(iter: T) -> Self {
    let mut trie = Self::new();
    for (key, value) in iter {
      trie.insert(key.as_slice(), value);
    }
    trie
  }
}

impl<C, V, A: SharedAllocator> Radix<C, V, A>
where
  C: Component,
  V: Clone,
{
  /// Inserts `value` at `key`, returning the previous value if the key was set.
  pub fn insert<K>(&mut self, key: &K, value: V) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_new_key!(key, |walk| self.inner.insert(walk, value)))
  }

  /// [`insert`](Self::insert) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was, and `value` has been dropped.
  pub fn try_insert<K>(&mut self, key: &K, value: V) -> Result<Option<V>, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_new_key!(key, |walk| self.inner.insert(walk, value))?)
  }

  /// Removes and returns the value at exactly `key`, if any.
  pub fn remove<K>(&mut self, key: &K) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.remove(walk)))
  }

  /// [`remove`](Self::remove) for an allocator that can be full. A removal
  /// allocates to copy what a snapshot shares, and to join two long labels.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_remove<K>(&mut self, key: &K) -> Result<Option<V>, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.remove(walk))?)
  }

  /// Deletes the value at exactly `key`, preserving any surviving strict
  /// descendants, and returns `true` iff a value was removed.
  ///
  /// Unlike [`remove`](Self::remove), this discards the removed value without
  /// cloning it even when the matched node is shared with a snapshot — only
  /// retained ancestors on the copied path may be cloned by copy-on-write, as in
  /// every mutator. Like `remove`, an absent key performs no copy-on-write and
  /// preserves structural sharing.
  pub fn delete_exact<K>(&mut self, key: &K) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.delete_exact(walk)))
  }

  /// [`delete_exact`](Self::delete_exact) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_delete_exact<K>(&mut self, key: &K) -> Result<bool, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.delete_exact(walk))?)
  }

  /// Inserts, replaces in place, or removes the entry at `key` in a single lazy trie
  /// descent by applying `f` to the current value (`Option<V>`).
  ///
  /// - `f(None) -> None`: no-op; performs zero copy-on-write and preserves structural sharing.
  /// - `f(None) -> Some(v)`: inserts `v`.
  /// - `f(Some(old)) -> Some(new)`: replaces `old` in place without unlinking or re-splitting
  ///   edges; when the target node is uniquely owned (refcount 1), `old` is moved into `f`
  ///   without cloning.
  /// - `f(Some(old)) -> None`: removes the entry and re-compresses the path.
  ///
  /// # Panic safety
  ///
  /// Strong exception safety holds if `C`/`V` `Clone`/`Ord`, `f(None)`, or a
  /// shared-node `f(Some(old))` panics (the trie and `len` remain unchanged). On a
  /// uniquely owned target node (refcount 1), `old` is moved into `f(Some(old))`
  /// without cloning so in-place copy-on-write values preserve refcount 1; if `f` panics
  /// after taking `old`, the entry is cleanly removed and the trie remains canonical
  /// with an accurate `len` (basic exception guarantee). A number, a `bool`, a `char` or
  /// `()` is always copied, so there nothing has changed. Panics before mutating the
  /// trie if `f(None)` mutates an aliased interior-mutable key component in a way that
  /// invalidates the insertion or split order.
  pub fn upsert_with<K, F>(&mut self, key: &K, f: F)
  where
    K: RadixKey<Owned = C> + ?Sized,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    or_abort(with_new_key!(key, |walk| self.inner.upsert_with(walk, f)));
  }

  /// [`upsert_with`](Self::upsert_with) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was. If `f` has run, what it gave
  /// back has been dropped.
  pub fn try_upsert_with<K, F>(&mut self, key: &K, f: F) -> Result<(), AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    Ok(with_new_key!(key, |walk| self.inner.upsert_with(walk, f))?)
  }

  /// Removes every *strict* descendant of `key` (the value at `key`, if any, is
  /// kept). Returns the number of values removed. Clones no *removed* value — only
  /// the copy-on-write path to `key` may be duplicated, as in every mutator.
  pub fn remove_descendants<K>(&mut self, key: &K) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.remove_descendants(walk)))
  }

  /// [`remove_descendants`](Self::remove_descendants) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_remove_descendants<K>(&mut self, key: &K) -> Result<usize, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.remove_descendants(walk))?)
  }

  /// Removes every *strict* descendant of `key` and returns their values (the
  /// value at `key`, if any, is kept). Clones values out before unlinking.
  pub fn drain_descendants<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.drain_descendants(walk)))
  }

  /// [`drain_descendants`](Self::drain_descendants) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_drain_descendants<K>(&mut self, key: &K) -> Result<Vec<V, A>, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.drain_descendants(walk))?)
  }

  /// Removes the value at `key` **and** every strict descendant (node-inclusive;
  /// go-immutable-radix's `DeletePrefix`), returning the number of values removed.
  ///
  /// Contrast [`remove_descendants`](Radix::remove_descendants), which keeps the
  /// value stored at `key` itself. Clones no *removed* value — only retained
  /// ancestors on the copied path may be cloned by copy-on-write, as in every
  /// mutator.
  pub fn delete_prefix<K>(&mut self, key: &K) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.delete_prefix(walk)))
  }

  /// [`delete_prefix`](Self::delete_prefix) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_delete_prefix<K>(&mut self, key: &K) -> Result<usize, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.delete_prefix(walk))?)
  }

  /// Removes the value at `key` **and** every strict descendant (node-inclusive)
  /// and returns their values in ascending key order (the value at `key` itself,
  /// if any, first). Clones values out before unlinking.
  pub fn drain_prefix<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.drain_prefix(walk)))
  }

  /// [`drain_prefix`](Self::drain_prefix) for an allocator that can be full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_drain_prefix<K>(&mut self, key: &K) -> Result<Vec<V, A>, AllocError>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.drain_prefix(walk))?)
  }
}

/// Iterator over references to every value in a [`Radix`], in key order.
///
/// Created by [`Radix::values`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Values<'a, C, V, A: Allocator = Global> {
  inner: ExactValueIter<'a, Kind, C, V, A>,
}

impl<C, V, A: Allocator + Clone> Clone for Values<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for Values<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Values").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator> Iterator for Values<'a, C, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn count(self) -> usize {
    self.inner.count()
  }

  #[inline]
  fn last(self) -> Option<Self::Item> {
    self.inner.last()
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<C, V, A: Allocator> DoubleEndedIterator for Values<'_, C, V, A> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back()
  }

  #[inline]
  fn rfold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.rfold(init, f)
  }
}

impl<C, V, A: Allocator> ExactSizeIterator for Values<'_, C, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<C, V, A: Allocator> FusedIterator for Values<'_, C, V, A> {}

/// Iterator over references to the values of `key`'s ancestors (inclusive).
///
/// Created by [`Radix::ancestors`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Ancestors<'a, V, A: Allocator = Global> {
  inner: SliceIter<'a, V, A>,
}

impl<'a, V, A: Allocator> Ancestors<'a, V, A> {
  /// Returns the remaining unyielded value references in iteration order.
  #[inline]
  #[must_use]
  pub fn as_slice(&self) -> &[&'a V] {
    self.inner.as_slice()
  }
}

impl<V, A: Allocator + Clone> Clone for Ancestors<'_, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<V: fmt::Debug, A: Allocator> fmt::Debug for Ancestors<'_, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Ancestors").field(&self.as_slice()).finish()
  }
}

impl<'a, V, A: Allocator> Iterator for Ancestors<'a, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn count(self) -> usize {
    self.inner.count()
  }

  #[inline]
  fn last(self) -> Option<Self::Item> {
    self.inner.last()
  }

  #[inline]
  fn nth(&mut self, n: usize) -> Option<Self::Item> {
    self.inner.nth(n)
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<V, A: Allocator> DoubleEndedIterator for Ancestors<'_, V, A> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back()
  }

  #[inline]
  fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
    self.inner.nth_back(n)
  }

  #[inline]
  fn rfold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.rfold(init, f)
  }
}

impl<V, A: Allocator> ExactSizeIterator for Ancestors<'_, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<V, A: Allocator> FusedIterator for Ancestors<'_, V, A> {}

/// Iterator over references to the values of `key`'s descendants — strict, or
/// node-inclusive.
///
/// Created by [`Radix::descendants`] (strict) and
/// [`Radix::descendants_inclusive`] (node-inclusive).
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Descendants<'a, C, V, A: Allocator = Global> {
  inner: ValueIter<'a, Kind, C, V, A>,
}

impl<C, V, A: Allocator + Clone> Clone for Descendants<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for Descendants<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Descendants")
      .field(&DebugIter(self))
      .finish()
  }
}

impl<'a, C, V, A: Allocator> Iterator for Descendants<'a, C, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<C, V, A: Allocator> FusedIterator for Descendants<'_, C, V, A> {}

/// Iterator over references to every value in a [`Radix`], in reverse key order.
///
/// Created by [`Radix::values_rev`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct RevValues<'a, C, V, A: Allocator = Global> {
  inner: ExactRevValueIter<'a, Kind, C, V, A>,
}

impl<C, V, A: Allocator + Clone> Clone for RevValues<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for RevValues<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("RevValues").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator> Iterator for RevValues<'a, C, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn count(self) -> usize {
    self.inner.count()
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<C, V, A: Allocator> ExactSizeIterator for RevValues<'_, C, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<C, V, A: Allocator> FusedIterator for RevValues<'_, C, V, A> {}

/// Iterator over references to `key`'s strict descendants, in reverse key order.
///
/// Created by [`Radix::descendants_rev`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct RevDescendants<'a, C, V, A: Allocator = Global> {
  inner: RevValueIter<'a, Kind, C, V, A>,
}

impl<C, V, A: Allocator + Clone> Clone for RevDescendants<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for RevDescendants<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("RevDescendants")
      .field(&DebugIter(self))
      .finish()
  }
}

impl<'a, C, V, A: Allocator> Iterator for RevDescendants<'a, C, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<C, V, A: Allocator> FusedIterator for RevDescendants<'_, C, V, A> {}

/// Iterator over `(key, value)` entries within a range or prefix, ascending from
/// the front and descending from the back.
///
/// Each item's key is reconstructed as a `Vec` of its components. Created by
/// [`Radix::iter`], [`Radix::range`], [`Radix::seek_lower_bound`],
/// [`Radix::walk_prefix`], and [`Radix::walk_prefix_strict`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Range<'a, C, V, A: Allocator = Global> {
  inner: RangeIter<'a, Kind, C, V, A>,
}

impl<C: Clone, V, A: Allocator + Clone> Clone for Range<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Component, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for Range<'_, C, V, A>
where
  C::Key<A>: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Range").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator + Clone> Iterator for Range<'a, C, V, A>
where
  C: Component,
{
  type Item = (C::Key<A>, &'a V);

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next().map(entry)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn last(self) -> Option<Self::Item> {
    self.inner.last().map(entry)
  }

  #[inline]
  fn fold<B, F>(self, init: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, |acc, item| f(acc, entry(item)))
  }
}

impl<C, V, A: Allocator + Clone> DoubleEndedIterator for Range<'_, C, V, A>
where
  C: Component,
{
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back().map(entry)
  }

  #[inline]
  fn rfold<B, F>(self, init: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.rfold(init, |acc, item| f(acc, entry(item)))
  }
}

impl<C, V, A: Allocator + Clone> FusedIterator for Range<'_, C, V, A> where C: Component {}

/// Iterator over `(key, value)` entries within a range, in **descending** key order
/// (the reverse of [`Range`]).
///
/// Created by [`Radix::range_rev`], [`Radix::seek_reverse_lower_bound`],
/// [`Radix::walk_prefix_rev`], and [`Radix::walk_prefix_strict_rev`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct RevRange<'a, C, V, A: Allocator = Global> {
  inner: RevRangeIter<'a, Kind, C, V, A>,
}

impl<C: Clone, V, A: Allocator + Clone> Clone for RevRange<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Component, V: fmt::Debug, A: Allocator + Clone> fmt::Debug for RevRange<'_, C, V, A>
where
  C::Key<A>: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("RevRange").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator + Clone> Iterator for RevRange<'a, C, V, A>
where
  C: Component,
{
  type Item = (C::Key<A>, &'a V);

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next().map(entry)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn fold<B, F>(self, init: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, |acc, item| f(acc, entry(item)))
  }
}

impl<C, V, A: Allocator + Clone> FusedIterator for RevRange<'_, C, V, A> where C: Component {}

/// Iterator over every key in a [`Radix`], in ascending key order.
///
/// Each key is reconstructed as a `Vec` of its components. Created by
/// [`Radix::keys`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Keys<'a, C, V, A: Allocator = Global> {
  inner: Range<'a, C, V, A>,
}

impl<C: Clone, V, A: Allocator + Clone> Clone for Keys<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Component, V, A: Allocator + Clone> fmt::Debug for Keys<'_, C, V, A>
where
  C::Key<A>: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Keys").field(&DebugIter(self)).finish()
  }
}

impl<C, V, A: Allocator + Clone> Iterator for Keys<'_, C, V, A>
where
  C: Component,
{
  type Item = C::Key<A>;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next().map(|(k, _)| k)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }

  #[inline]
  fn fold<B, F>(self, init: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, move |acc, (k, _)| f(acc, k))
  }
}

impl<C, V, A: Allocator + Clone> DoubleEndedIterator for Keys<'_, C, V, A>
where
  C: Component,
{
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back().map(|(k, _)| k)
  }

  #[inline]
  fn rfold<B, F>(self, init: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.rfold(init, move |acc, (k, _)| f(acc, k))
  }
}

impl<C, V, A: Allocator + Clone> FusedIterator for Keys<'_, C, V, A> where C: Component {}

/// The owned `(key, value)` entry a [`PathEntries`] iterator yields.
type PathEntry<'a, C, V, A> = (<C as Component>::Key<A>, &'a V);

/// Iterator over `(key, value)` entries along a root-to-`key` path — the stored keys
/// that are prefixes of the query key.
///
/// Created by [`Radix::walk_path`] (ascending) and [`Radix::walk_path_rev`]
/// (descending).
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct PathEntries<'a, C: Component, V, A: Allocator = Global> {
  inner: <Vec<PathEntry<'a, C, V, A>, A> as IntoIterator>::IntoIter,
}

impl<'a, C: Component, V, A: Allocator> PathEntries<'a, C, V, A> {
  #[inline]
  fn new(entries: Vec<(Vec<C, A>, &'a V), A>) -> Self
  where
    A: Clone,
  {
    let alloc = entries.allocator().clone();
    Self {
      inner: collect_in(entries.into_iter().map(entry), alloc).into_iter(),
    }
  }

  /// Returns the remaining unyielded `(key, value)` entries in iteration order.
  #[inline]
  #[must_use]
  pub fn as_slice(&self) -> &[(C::Key<A>, &'a V)] {
    self.inner.as_slice()
  }
}

impl<C: Component, V, A: Allocator + Clone> Clone for PathEntries<'_, C, V, A>
where
  C::Key<A>: Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Component, V: fmt::Debug, A: Allocator> fmt::Debug for PathEntries<'_, C, V, A>
where
  C::Key<A>: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("PathEntries")
      .field(&self.as_slice())
      .finish()
  }
}

impl<'a, C: Component, V, A: Allocator> Iterator for PathEntries<'a, C, V, A> {
  type Item = PathEntry<'a, C, V, A>;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  #[inline]
  fn count(self) -> usize {
    self.inner.count()
  }

  #[inline]
  fn last(self) -> Option<Self::Item> {
    self.inner.last()
  }

  #[inline]
  fn nth(&mut self, n: usize) -> Option<Self::Item> {
    self.inner.nth(n)
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.fold(init, f)
  }
}

impl<C: Component, V, A: Allocator> DoubleEndedIterator for PathEntries<'_, C, V, A> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back()
  }

  #[inline]
  fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
    self.inner.nth_back(n)
  }

  #[inline]
  fn rfold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.inner.rfold(init, f)
  }
}

impl<C: Component, V, A: Allocator> ExactSizeIterator for PathEntries<'_, C, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<C: Component, V, A: Allocator> FusedIterator for PathEntries<'_, C, V, A> {}

#[cfg(test)]
#[allow(dead_code, reason = "the tests of each face need only some of it")]
impl<C, V, A: Allocator> Radix<C, V, A>
where
  C: Component,
{
  /// Test-only: number of direct edges from the root.
  pub(crate) fn root_child_count(&self) -> usize {
    self.inner.root_child_count()
  }

  /// Test-only: whether the root holds a value.
  pub(crate) fn root_has_value(&self) -> bool {
    self.inner.root_has_value()
  }

  /// Test-only: the true value count by walking the trie.
  pub(crate) fn count_values(&self) -> usize {
    self.inner.count_values()
  }

  /// Test-only: whether the trie is in canonical path-compressed form.
  pub(crate) fn is_canonical(&self) -> bool {
    self.inner.is_canonical()
  }

  /// Test-only: the child subtree pointer for the root edge starting with
  /// `first`, for structural-sharing (`ptr_eq`) assertions.
  pub(crate) fn edge_child(&self, first: &C) -> Option<crate::node::Link<Kind, C, V, A>> {
    self.inner.edge_child(first)
  }
}
