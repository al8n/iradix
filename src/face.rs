//! The trie as its users see it. This file is a module of [`crate::sync`] and once more of
//! [`crate::unsync`], which say with `Kind` how the links to a node are counted.

use std::{
  alloc::Global,
  vec::{IntoIter, Vec},
};

use core::{
  alloc::{AllocError, Allocator},
  fmt,
  iter::FusedIterator,
  ops::{
    Bound::{self, Included, Unbounded},
    RangeBounds,
  },
};

use super::Kind;
use crate::{
  Component, RadixKey, Scratch, SharedAllocator,
  node::{AnyWalk, Cursor, IterWalk, NoRoom, Root, SliceWalk, or_abort},
};

/// Calls a function of the trie with the walk that fits the key.
macro_rules! with_walk {
  ($key:ident, |$walk:ident| $call:expr) => {
    match $key.as_stored() {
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
    match $key.as_stored() {
      Some(components) => {
        if !K::IS_TEXT {
          C::check(components);
        }
        let $walk = SliceWalk::new(components);
        $call
      }
      None if C::IS_CHECKED => {
        // What is checked is what is stored, also if the key is another one the next time.
        let components: Vec<C> = $key.components().map(K::to_stored).collect();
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

/// A generic, persistent (copy-on-write) radix trie.
///
/// Keys decompose into stored components `C` via [`RadixKey`]. The allocator
/// `A` defaults to `Global`. [`Radix::new_in`] selects the allocator for nodes,
/// labels and drained values. Edits and snapshots require `A:` [`SharedAllocator`]. A read
/// never asks that allocator for memory: exact lookups and longest-prefix matches need none,
/// and an iterator and the keys that it gives back have theirs from the global allocator.
///
/// A [`clone`](Clone::clone) is a snapshot: it is `O(1)`, shares all nodes with the
/// original, and no later edit reaches it. An edit takes `&mut self`. It changes in place
/// what is shared with nobody, and copies what a snapshot shares: no more than the nodes
/// from the root to the place of the change. So a batch of edits is simply a sequence of
/// calls. The cost of a snapshot includes cloning the allocator.
///
/// [`shares_prefix`](Self::shares_prefix) says whether two versions still have the same
/// entries below a key, by the nodes that they share.
///
/// # Limits
///
/// Keys can be nested to any depth: no operation takes more of the stack for a deep trie.
/// A node has its edges in one block of memory, so an edit under a snapshot copies all
/// edges of each node on its way, and a node does not give room back when it loses edges.
/// A value that is an integer or a float of at most 64 bits, a `bool`, a `char` or `()`
/// lies in the edge that leads to it, and any other value has a block of its own.
///
/// # Bounds
///
/// The struct itself puts no bound on `C`. All functions with a key ask for
/// `C: Component`, which every `Ord + Clone` type is, and edits for `V: Clone`. Reads
/// return `&V`, and keys as `Vec<C>`, or as [`String`](std::string::String) where `C` is
/// [`Utf8`](crate::Utf8).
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
    K: RadixKey<Stored = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.get(walk))
  }

  /// Returns `true` if a value is stored at exactly `key`.
  #[inline]
  pub fn contains<K>(&self, key: &K) -> bool
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    self.get(key).is_some()
  }

  /// Returns the value of the deepest stored key that is a prefix of `key`,
  /// **inclusive** of an exact match (longest-prefix match).
  #[inline]
  pub fn get_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.ancestor(walk, true))
  }

  /// Returns the value of the deepest stored key that is a *strict* prefix of
  /// `key` (excludes an exact match).
  #[inline]
  pub fn strict_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    with_walk!(key, |walk| self.inner.ancestor(walk, false))
  }

  /// Returns `true` if any stored key is a prefix of `key` (inclusive).
  #[inline]
  pub fn has_ancestor<K>(&self, key: &K) -> bool
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    self.get_ancestor(key).is_some()
  }
}

/// Iterators give entries in the order of their keys, component by component, and from
/// both ends: `.rev()` gives them in the opposite order.
impl<C: Component, V, A: Allocator> Radix<C, V, A> {
  /// Iterates over every entry.
  #[inline]
  pub fn iter(&self) -> Iter<'_, C, V, A> {
    Iter::new(|cursor| cursor.start(&self.inner))
  }

  /// Iterates over every key.
  #[inline]
  pub fn keys(&self) -> Keys<'_, C, V, A> {
    Keys::new(|cursor| cursor.start(&self.inner))
  }

  /// Iterates over every value, in the order of the keys. No key is put together.
  #[inline]
  pub fn values(&self) -> Values<'_, C, V, A> {
    Values::new(|cursor| cursor.start(&self.inner))
  }

  /// Iterates over the entries whose keys lie within `range`.
  ///
  /// Each end can be included, excluded or open. If the lower bound is greater than the
  /// upper one, or both are the same key and it is excluded, there are none.
  #[inline]
  pub fn range<K, R>(&self, range: R) -> Range<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
    R: RangeBounds<K>,
  {
    let (lower, upper) = bounds(&range);
    Range::new(|cursor| or_abort(cursor.start_range(&self.inner, lower, upper)))
  }

  /// [`range`](Self::range) without the keys.
  #[inline]
  pub fn values_range<K, R>(&self, range: R) -> ValuesRange<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
    R: RangeBounds<K>,
  {
    let (lower, upper) = bounds(&range);
    ValuesRange::new(|cursor| or_abort(cursor.start_range(&self.inner, lower, upper)))
  }

  /// Iterates over the entries whose keys are `>= key` (go-immutable-radix's
  /// `SeekLowerBound`). The same as [`range(key..)`](Self::range).
  #[inline]
  pub fn seek_lower_bound<K>(&self, key: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    self.range::<K, _>((Included(key), Unbounded))
  }

  /// Iterates over the entries whose keys begin with `prefix`, **including** `prefix`
  /// itself (go-immutable-radix's `WalkPrefix`).
  #[inline]
  pub fn walk_prefix<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Range::new(|cursor| {
      or_abort(with_walk!(prefix, |walk| cursor.start_prefix(
        &self.inner,
        walk,
        true
      )));
    })
  }

  /// Iterates over the entries whose keys begin with `prefix` and are longer.
  #[inline]
  pub fn walk_prefix_strict<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Range::new(|cursor| {
      or_abort(with_walk!(prefix, |walk| cursor.start_prefix(
        &self.inner,
        walk,
        false
      )));
    })
  }

  /// [`range`](Self::range) in memory that you keep for one scan after the other. It
  /// lends the keys, and reports a full allocator.
  ///
  /// # Errors
  ///
  /// The allocator of `scratch` had no room.
  #[inline]
  pub fn scan<'s, K, R, B>(
    &self,
    range: R,
    scratch: &'s mut Scratch<C, B>,
  ) -> Result<Scan<'_, 's, C, V, A, B>, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
    R: RangeBounds<K>,
    B: Allocator + Clone,
  {
    let (lower, upper) = bounds(&range);
    Scan::new(scratch, |cursor| {
      cursor.start_range(&self.inner, lower, upper)
    })
  }

  /// [`walk_prefix`](Self::walk_prefix) as a [`scan`](Self::scan).
  ///
  /// # Errors
  ///
  /// The allocator of `scratch` had no room.
  #[inline]
  pub fn scan_prefix<'s, K, B>(
    &self,
    prefix: &K,
    scratch: &'s mut Scratch<C, B>,
  ) -> Result<Scan<'_, 's, C, V, A, B>, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
    B: Allocator + Clone,
  {
    Scan::new(scratch, |cursor| {
      with_walk!(prefix, |walk| cursor.start_prefix(&self.inner, walk, true))
    })
  }

  /// Iterates over the values of every *strict* descendant of `key`: of the keys that
  /// begin with `key` and are longer.
  #[inline]
  pub fn descendants<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Descendants::new(|cursor| {
      or_abort(with_walk!(key, |walk| cursor.start_prefix(
        &self.inner,
        walk,
        false
      )));
    })
  }

  /// Iterates over the values of every descendant of `key`, **including the value at
  /// `key` itself**.
  #[inline]
  pub fn descendants_inclusive<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Descendants::new(|cursor| {
      or_abort(with_walk!(key, |walk| cursor.start_prefix(
        &self.inner,
        walk,
        true
      )));
    })
  }

  /// Iterates over the values of every stored key that is a prefix of `key`,
  /// **inclusive** of an exact match, from the shortest key on.
  #[inline]
  pub fn ancestors<K>(&self, key: &K) -> Ancestors<'_, V>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    let values = with_walk!(key, |walk| self.inner.ancestors(walk));
    Ancestors {
      inner: values.into_iter(),
    }
  }

  /// [`ancestors`](Self::ancestors) with their keys (go-immutable-radix's `WalkPath`).
  #[inline]
  pub fn walk_path<K>(&self, key: &K) -> PathEntries<'_, C, V>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    let entries = with_walk!(key, |walk| self.inner.ancestor_entries(walk));
    PathEntries {
      inner: entries.into_iter(),
    }
  }

  /// Returns the smallest key and its value, or `None` if the trie is empty.
  #[inline]
  pub fn minimum(&self) -> Option<(C::Key, &V)> {
    self.inner.minimum()
  }

  /// Returns the largest key and its value, or `None` if the trie is empty.
  #[inline]
  pub fn maximum(&self) -> Option<(C::Key, &V)> {
    self.inner.maximum()
  }

  /// Returns the value of the smallest key. This allocates nothing.
  #[inline]
  pub fn first_value(&self) -> Option<&V> {
    self.inner.first_value()
  }

  /// Returns the value of the largest key. This allocates nothing.
  #[inline]
  pub fn last_value(&self) -> Option<&V> {
    self.inner.last_value()
  }
}

/// What two versions have in common.
impl<C: Component, V, A: Allocator> Radix<C, V, A> {
  /// Whether both tries have the very same nodes, as a trie and its clone have until one
  /// of them is edited. All empty tries are the same in this sense.
  #[inline]
  pub fn ptr_eq(&self, other: &Self) -> bool {
    self.inner.ptr_eq(&other.inner)
  }

  /// Whether both tries share everything at `prefix` and below. It takes two lookups and
  /// no allocation.
  ///
  /// `true` means that both have the same entries there, or none. `false` means that
  /// something was written there since one was a clone of the other. The entries can still
  /// be equal: when a value was written once more, or when the entry at `prefix` is as it
  /// was and one below it was written.
  ///
  /// # Examples
  ///
  /// ```
  /// use iradix::sync::Radix;
  ///
  /// let mut old = Radix::new();
  /// old.insert("jobs/1", 1);
  /// old.insert("users/1", 2);
  /// let mut new = old.clone();
  /// new.insert("jobs/2", 3);
  /// assert!(new.shares_prefix(&old, "users/"));
  /// assert!(!new.shares_prefix(&old, "jobs/"));
  /// assert!(new.shares_prefix(&old, "jobs/1"));
  /// ```
  #[inline]
  pub fn shares_prefix<K>(&self, other: &Self, prefix: &K) -> bool
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    self.ptr_eq(other) || {
      let ours = with_walk!(prefix, |walk| self.inner.place(walk));
      ours.is_same(with_walk!(prefix, |walk| other.inner.place(walk)))
    }
  }

  /// Calls `f` for each entry of `marks` whose key is a prefix that this trie does not
  /// [share](Self::shares_prefix) with `base`. It is called once for an entry, in no
  /// particular order.
  ///
  /// So somebody who waits for a change below a key can leave a mark there. This takes
  /// time for what was written since `base`, and not for what is marked.
  ///
  /// # Examples
  ///
  /// ```
  /// use iradix::sync::Radix;
  ///
  /// let mut waiting = Radix::new();
  /// waiting.insert("jobs/", "a worker");
  /// waiting.insert("users/", "a login");
  ///
  /// let old = Radix::new();
  /// let mut new = old.clone();
  /// new.insert("jobs/1", 1);
  /// let mut called = Vec::new();
  /// new.for_each_changed(&old, &waiting, |who| called.push(*who));
  /// assert_eq!(called, ["a worker"]);
  /// ```
  pub fn for_each_changed<M, B>(&self, base: &Self, marks: &Radix<C, M, B>, f: impl FnMut(&M))
  where
    B: Allocator,
  {
    self.inner.for_each_changed(&base.inner, &marks.inner, f);
  }
}

/// The two ends of a range as walks.
fn bounds<'k, K: RadixKey + ?Sized>(
  range: &'k impl RangeBounds<K>,
) -> (Bound<AnyWalk<'k, K>>, Bound<AnyWalk<'k, K>>) {
  (
    range.start_bound().map(AnyWalk::new),
    range.end_bound().map(AnyWalk::new),
  )
}

impl<'a, C, V, A> IntoIterator for &'a Radix<C, V, A>
where
  C: Component,
  A: Allocator,
{
  type Item = (C::Key, &'a V);
  type IntoIter = Iter<'a, C, V, A>;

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
    K: RadixKey<Stored = C> + ?Sized,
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
    K: RadixKey<Stored = C> + ?Sized,
  {
    Ok(with_new_key!(key, |walk| self.inner.insert(walk, value))?)
  }

  /// Removes and returns the value at exactly `key`, if any.
  pub fn remove<K>(&mut self, key: &K) -> Option<V>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.remove(walk)))
  }

  /// [`remove`](Self::remove) for an allocator that can be full. A removal
  /// allocates to copy what a snapshot shares, to join two long labels, and to
  /// walk a shared path deeper than 16 levels.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_remove<K>(&mut self, key: &K) -> Result<Option<V>, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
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
    K: RadixKey<Stored = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.delete_exact(walk)))
  }

  /// [`delete_exact`](Self::delete_exact) for an allocator that can be full.
  /// Below a snapshot deeper than 16 levels, walking the path also takes space
  /// from the trie's allocator and can fail when it is full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_delete_exact<K>(&mut self, key: &K) -> Result<bool, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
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
  /// with an accurate `len` (basic exception guarantee). An integer or a float of at most
  /// 64 bits, a `bool`, a `char` or `()` is always copied, so there nothing has changed.
  /// Panics before mutating the
  /// trie if `f(None)` mutates an aliased interior-mutable key component in a way that
  /// invalidates the insertion or split order.
  ///
  /// Replacing the value of a uniquely owned node allocates nothing, so it also works when
  /// the allocator is full. Removing its entry can take room for a longer label. That is
  /// allocated when `f` has returned `None` or has panicked, and if there is no room then,
  /// the process aborts: `old` is gone, so the entry could not stay either.
  pub fn upsert_with<K, F>(&mut self, key: &K, f: F)
  where
    K: RadixKey<Stored = C> + ?Sized,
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
  ///
  /// To keep this promise, the room for a removal is allocated before `f` gets the value of
  /// a uniquely owned node. If there is none, `f` gets a clone, as it does for a shared node.
  /// A value that it returns replaces the old one without any room, so only `None` is an
  /// error then.
  pub fn try_upsert_with<K, F>(&mut self, key: &K, f: F) -> Result<(), AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    with_new_key!(key, |walk| self.inner.try_upsert_with(walk, f))?;
    Ok(())
  }

  /// Removes every *strict* descendant of `key` (the value at `key`, if any, is
  /// kept). Returns the number of values removed. Clones no *removed* value — only
  /// the copy-on-write path to `key` may be duplicated, as in every mutator.
  pub fn remove_descendants<K>(&mut self, key: &K) -> usize
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.remove_descendants(walk)))
  }

  /// [`remove_descendants`](Self::remove_descendants) for an allocator that can be full.
  /// Deeper than 16 levels, walking a shared path or counting the removed values takes
  /// space from the trie's allocator and can fail when it is full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_remove_descendants<K>(&mut self, key: &K) -> Result<usize, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.remove_descendants(walk))?)
  }

  /// Removes every *strict* descendant of `key` and returns their values (the
  /// value at `key`, if any, is kept). Clones values out before unlinking.
  pub fn drain_descendants<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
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
    K: RadixKey<Stored = C> + ?Sized,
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
    K: RadixKey<Stored = C> + ?Sized,
  {
    or_abort(with_walk!(key, |walk| self.inner.delete_prefix(walk)))
  }

  /// [`delete_prefix`](Self::delete_prefix) for an allocator that can be full.
  /// Deeper than 16 levels, walking a shared path or counting the removed values takes
  /// space from the trie's allocator and can fail when it is full.
  ///
  /// # Errors
  ///
  /// The allocator had no room. The trie is as it was.
  pub fn try_delete_prefix<K>(&mut self, key: &K) -> Result<usize, AllocError>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.delete_prefix(walk))?)
  }

  /// Removes the value at `key` **and** every strict descendant (node-inclusive)
  /// and returns their values in ascending key order (the value at `key` itself,
  /// if any, first). Clones values out before unlinking.
  pub fn drain_prefix<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Stored = C> + ?Sized,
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
    K: RadixKey<Stored = C> + ?Sized,
  {
    Ok(with_walk!(key, |walk| self.inner.drain_prefix(walk))?)
  }
}

/// Shows what is left of an iterator as a list.
struct List<I>(I);

impl<I> fmt::Debug for List<I>
where
  I: Iterator + Clone,
  I::Item: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_list().entries(self.0.clone()).finish()
  }
}

/// An iterator over a [`Cursor`], and what it gives for a key and a value.
macro_rules! cursor {
  (
    $(#[$doc:meta])*
    $name:ident, keys: $keys:literal, exact: $exact:literal, $item:ty,
    |$key:pat_param, $value:pat_param| $give:expr
  ) => {
    $(#[$doc])*
    #[must_use = "iterators are lazy and do nothing unless consumed"]
    pub struct $name<'a, C, V, A: Allocator = Global> {
      inner: Cursor<'a, Kind, C, V, A, Global, { $keys }>,
    }

    impl<'a, C: Component, V, A: Allocator> $name<'a, C, V, A> {
      #[inline]
      fn new(start: impl FnOnce(&mut Cursor<'a, Kind, C, V, A, Global, { $keys }>)) -> Self {
        let mut inner = Cursor::new_in(Global);
        start(&mut inner);
        Self { inner }
      }
    }

    impl<C: Clone, V, A: Allocator> Clone for $name<'_, C, V, A> {
      #[inline]
      fn clone(&self) -> Self {
        Self {
          inner: self.inner.clone(),
        }
      }
    }

    impl<'a, C: Component, V, A: Allocator> fmt::Debug for $name<'a, C, V, A>
    where
      $item: fmt::Debug,
    {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple(stringify!($name))
          .field(&List(self.clone()))
          .finish()
      }
    }

    impl<'a, C: Component, V, A: Allocator> Iterator for $name<'a, C, V, A> {
      type Item = $item;

      #[inline]
      fn next(&mut self) -> Option<Self::Item> {
        let $value = or_abort(self.inner.next())?;
        let $key = self.inner.front_key();
        Some($give)
      }

      #[inline]
      fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.inner.left();
        (if $exact { left } else { 0 }, Some(left))
      }

      #[inline]
      fn count(self) -> usize {
        if $exact {
          self.inner.left()
        } else {
          self.inner.fold(0, |count, _, _| count + 1)
        }
      }

      #[inline]
      fn last(mut self) -> Option<Self::Item> {
        self.next_back()
      }

      // No key is put together for what is left out.
      #[inline]
      fn nth(&mut self, n: usize) -> Option<Self::Item> {
        for _ in 0..n {
          or_abort(self.inner.next())?;
        }
        self.next()
      }

      #[inline]
      fn fold<B, F>(self, init: B, mut f: F) -> B
      where
        F: FnMut(B, Self::Item) -> B,
      {
        self.inner.fold(init, |acc, $key, $value| f(acc, $give))
      }
    }

    impl<C: Component, V, A: Allocator> DoubleEndedIterator for $name<'_, C, V, A> {
      #[inline]
      fn next_back(&mut self) -> Option<Self::Item> {
        let $value = or_abort(self.inner.next_back())?;
        let $key = self.inner.back_key();
        Some($give)
      }

      #[inline]
      fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        for _ in 0..n {
          or_abort(self.inner.next_back())?;
        }
        self.next_back()
      }

      #[inline]
      fn rfold<B, F>(self, init: B, mut f: F) -> B
      where
        F: FnMut(B, Self::Item) -> B,
      {
        self.inner.rfold(init, |acc, $key, $value| f(acc, $give))
      }
    }

    impl<C: Component, V, A: Allocator> FusedIterator for $name<'_, C, V, A> {}
  };
}

/// An iterator that knows its length.
macro_rules! exact {
  ($name:ident) => {
    impl<C: Component, V, A: Allocator> ExactSizeIterator for $name<'_, C, V, A> {
      #[inline]
      fn len(&self) -> usize {
        self.inner.left()
      }
    }
  };
}

/// An iterator that can lend its keys.
macro_rules! lending {
  ($name:ident) => {
    impl<'a, C: Component, V, A: Allocator> $name<'a, C, V, A> {
      /// The next entry, with its key as it lies in a buffer that is used for all keys.
      /// So this makes no copy of it, unlike [`next`](Iterator::next).
      #[inline]
      pub fn next_ref(&mut self) -> Option<(&C::View, &'a V)> {
        let value = or_abort(self.inner.next())?;
        Some((C::view(self.inner.front_key()), value))
      }

      /// [`next_ref`](Self::next_ref) from the other end.
      #[inline]
      pub fn next_back_ref(&mut self) -> Option<(&C::View, &'a V)> {
        let value = or_abort(self.inner.next_back())?;
        Some((C::view(self.inner.back_key()), value))
      }
    }
  };
}

cursor!(
  /// Iterator over every entry of a [`Radix`], which [`Radix::iter`] makes.
  Iter,
  keys: true,
  exact: true,
  (C::Key, &'a V),
  |key, value| (C::to_key(key), value)
);
exact!(Iter);
lending!(Iter);

cursor!(
  /// Iterator over every key of a [`Radix`], which [`Radix::keys`] makes.
  Keys,
  keys: true,
  exact: true,
  C::Key,
  |key, _| C::to_key(key)
);
exact!(Keys);

cursor!(
  /// Iterator over every value of a [`Radix`], which [`Radix::values`] makes.
  Values,
  keys: false,
  exact: true,
  &'a V,
  |_, value| value
);
exact!(Values);

cursor!(
  /// Iterator over the entries with keys within a range or with a prefix.
  ///
  /// [`Radix::range`], [`Radix::seek_lower_bound`], [`Radix::walk_prefix`] and
  /// [`Radix::walk_prefix_strict`] make one.
  Range,
  keys: true,
  exact: false,
  (C::Key, &'a V),
  |key, value| (C::to_key(key), value)
);
lending!(Range);

cursor!(
  /// Iterator over the values with keys within a range, which [`Radix::values_range`]
  /// makes.
  ValuesRange,
  keys: false,
  exact: false,
  &'a V,
  |_, value| value
);

cursor!(
  /// Iterator over the values of a key's descendants.
  ///
  /// [`Radix::descendants`] makes one without the key itself, and
  /// [`Radix::descendants_inclusive`] one with it.
  Descendants,
  keys: false,
  exact: false,
  &'a V,
  |_, value| value
);

/// The entries of a range or of a prefix, in the order of their keys and from both ends.
/// [`Radix::scan`] and [`Radix::scan_prefix`] make one.
///
/// Its memory is that of a [`Scratch`], which gets it back when the scan is dropped.
#[must_use = "a scan is lazy and does nothing unless consumed"]
pub struct Scan<'a, 's, C, V, A: Allocator = Global, B: Allocator = Global> {
  /// `None` only in `drop`.
  cursor: Option<Cursor<'a, Kind, C, V, A, B, true>>,
  scratch: &'s mut Scratch<C, B>,
}

impl<'a, 's, C: Component, V, A: Allocator, B: Allocator> Scan<'a, 's, C, V, A, B> {
  fn new(
    scratch: &'s mut Scratch<C, B>,
    start: impl FnOnce(&mut Cursor<'a, Kind, C, V, A, B, true>) -> Result<(), NoRoom>,
  ) -> Result<Self, AllocError>
  where
    B: Clone,
  {
    let mut cursor = Cursor::over(scratch.take());
    let started = start(&mut cursor);
    // This gives the memory back, also after an error.
    let scan = Self {
      cursor: Some(cursor),
      scratch,
    };
    started?;
    Ok(scan)
  }

  /// The next entry from the front, or `None` at the end.
  ///
  /// # Errors
  ///
  /// The allocator of the scratch had no room. No entry is lost: the next call tries to
  /// give the same one.
  #[inline]
  pub fn try_next(&mut self) -> Result<Option<(&C::View, &'a V)>, AllocError> {
    let Some(cursor) = &mut self.cursor else {
      return Ok(None);
    };
    let value = cursor.next()?;
    Ok(value.map(|value| (C::view(cursor.front_key()), value)))
  }

  /// [`try_next`](Self::try_next) from the back.
  ///
  /// # Errors
  ///
  /// As for `try_next`.
  #[inline]
  pub fn try_next_back(&mut self) -> Result<Option<(&C::View, &'a V)>, AllocError> {
    let Some(cursor) = &mut self.cursor else {
      return Ok(None);
    };
    let value = cursor.next_back()?;
    Ok(value.map(|value| (C::view(cursor.back_key()), value)))
  }
}

impl<C, V, A: Allocator, B: Allocator> Drop for Scan<'_, '_, C, V, A, B> {
  #[inline]
  fn drop(&mut self) {
    let cursor = self.cursor.take();
    self.scratch.put_back(cursor.map(Cursor::into_memory));
  }
}

/// An iterator over a list that was made at once.
macro_rules! list {
  ($name:ident<$($parameter:ident $(: $bound:path)?),+>, $item:ty) => {
    impl<'a, $($parameter $(: $bound)?),+> Clone for $name<'a, $($parameter),+>
    where
      $item: Clone,
    {
      #[inline]
      fn clone(&self) -> Self {
        Self {
          inner: self.inner.clone(),
        }
      }
    }

    impl<'a, $($parameter $(: $bound)?),+> fmt::Debug for $name<'a, $($parameter),+>
    where
      $item: fmt::Debug,
    {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple(stringify!($name))
          .field(&self.inner.as_slice())
          .finish()
      }
    }

    impl<'a, $($parameter $(: $bound)?),+> Iterator for $name<'a, $($parameter),+> {
      type Item = $item;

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
        self.inner.len()
      }

      #[inline]
      fn last(mut self) -> Option<Self::Item> {
        self.inner.next_back()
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

    impl<$($parameter $(: $bound)?),+> DoubleEndedIterator for $name<'_, $($parameter),+> {
      #[inline]
      fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
      }

      #[inline]
      fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
      }
    }

    impl<$($parameter $(: $bound)?),+> ExactSizeIterator for $name<'_, $($parameter),+> {}
    impl<$($parameter $(: $bound)?),+> FusedIterator for $name<'_, $($parameter),+> {}
  };
}

/// Iterator over the values of the stored keys that are a prefix of a key, which
/// [`Radix::ancestors`] makes.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Ancestors<'a, V> {
  inner: IntoIter<&'a V>,
}

list!(Ancestors<V>, &'a V);

/// Iterator over the entries whose keys are a prefix of a key, which
/// [`Radix::walk_path`] makes.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct PathEntries<'a, C: Component, V> {
  inner: IntoIter<(C::Key, &'a V)>,
}

list!(PathEntries<C: Component, V>, (C::Key, &'a V));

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
