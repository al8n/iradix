//! The thread-safe (`Send + Sync`) immutable radix face.
//!
//! [`Radix`] is an immutable snapshot with atomic, strong-only node ownership.
//! Snapshots and transactions are `Send + Sync` when `C`, `V` and the allocator
//! `A` are all `Send + Sync`. A committed edit leaves the original snapshot intact.
//!
//! Mutation goes through a [`Txn`] — open one with [`txn`](Radix::txn), edit the
//! owned working copy freely, then [`commit`](Txn::commit) it into the next
//! immutable tree. A one-shot edit is just `let mut t = r.txn(); t.insert(...); let
//! r = t.commit();`. This mirrors go-immutable-radix's `Tree` / `Txn` split.
//!
//! For a single-threaded trie that never shares a snapshot across threads, prefer
//! the cheaper non-atomic [`crate::unsync`] face.
//!
//! # Lock-free sharing
//!
//! `iradix` ships no built-in concurrent holder. Because a [`Radix`] is an
//! `O(1)`-clone immutable snapshot, you publish new versions yourself — typically
//! through an `arc_swap::ArcSwap<`[`Radix`]`<…>>`: readers `load` a wait-free
//! snapshot, and a writer opens a [`Txn`], commits it into the next `Radix`, and
//! publishes it with a compare-and-swap retry loop. See `examples/sync.rs`.
//!
//! The discipline is **commit → publish → notify**, in that order:
//! [`commit`](Txn::commit) builds the next tree but fires nothing, you make it the
//! live version (a winning compare-and-swap), and only the winner then notifies —
//! via `notify_changes_since` or by combining publication and notification
//! with `publish_to`. This is what makes the `watch` feature
//! sound under lock-free CAS publishing: a tree that loses the race is discarded
//! without ever notifying, so a lost CAS cannot strand or falsely wake a watcher.
//! With the `watch` feature, see `Watch`.

use std::{alloc::Global, vec::Vec};

use core::{
  alloc::Allocator,
  fmt,
  iter::FusedIterator,
  ops::{Bound, RangeBounds},
};

#[cfg(feature = "watch")]
use event_listener::EventListener;

// `Listener::{wait, wait_timeout}` (the blocking waits) are the only trait methods
// used; they need std.
#[cfg(all(feature = "watch", feature = "std"))]
use event_listener::Listener;

use crate::{
  RadixKey,
  node::{
    ArcKind, DebugIter, ExactRevValueIter, ExactValueIter, RangeIter, RevRangeIter, RevValueIter,
    Root, SliceIter, ValueIter, collect_in, materialize_bound,
  },
};

#[cfg(feature = "watch")]
use crate::node::{NodeArc, WatchSlot};

#[cfg(feature = "watch")]
#[cfg_attr(docsrs, doc(cfg(feature = "watch")))]
pub use watch::*;

#[cfg(feature = "watch")]
#[cfg_attr(docsrs, doc(cfg(feature = "watch")))]
mod watch;

/// A generic, persistent (copy-on-write) **immutable** radix trie, shareable across
/// threads.
///
/// Keys decompose into stored components `C` via [`RadixKey`]. The allocator
/// `A` defaults to `Global`. [`Radix::new_in`] selects the allocator for nodes,
/// labels, traversal state, reconstructed keys and drained values. Cloning a
/// snapshot or allocating a buffer requires `A: Clone`. Exact lookups and
/// longest-prefix matches only borrow the trie.
///
/// A `Radix` never mutates in place. A [`clone`](Clone::clone) is O(1) and shares
/// all structure with the original; a committed edit produces a *new* tree that
/// copies only the path from the root to the touched node, leaving every untouched
/// subtree physically shared with the prior version. The cost of a snapshot includes
/// cloning the allocator.
///
/// Mutation is via a [`Txn`]: open one with [`txn`](Radix::txn), edit the owned
/// working copy, then [`commit`](Txn::commit) into the next tree (see the example
/// below). To publish versions to shared readers, hold the snapshot in an `ArcSwap`
/// yourself — see the [module docs](crate::sync#lock-free-sharing). The publishing
/// discipline is **commit → publish → notify**: `commit` builds the tree but fires
/// no `watch` events; after a *winning* publish (e.g. a successful compare-and-swap)
/// the new version calls `notify_changes_since`. The `publish_to` method combines
/// publication and notification and only notifies on success.
///
/// # Examples
///
/// ```
/// use iradix::sync::Radix;
///
/// // A one-shot edit: open a txn, edit, commit. The original is untouched.
/// let base: Radix<u8, u32> = Radix::new();
/// let mut t = base.txn();
/// assert_eq!(t.insert(b"abc".as_slice(), 1), None);
/// let t1 = t.commit();
/// assert_eq!(base.get(b"abc".as_slice()), None); // original unchanged
/// assert_eq!(t1.get(b"abc".as_slice()), Some(&1));
///
/// // Batch several edits in a transaction, then commit.
/// let mut txn = t1.txn();
/// txn.insert(b"abd".as_slice(), 2);
/// txn.insert(b"b".as_slice(), 3);
/// let t2 = txn.commit();
/// assert_eq!(t2.len(), 3);
/// assert_eq!(t1.len(), 1); // the pre-txn tree is still frozen
/// ```
///
/// # Bounds
///
/// The struct itself puts no bound on `C`. Reads add `C: Ord`; the ordered reads
/// that rebuild a key (`iter` / `keys` / `minimum` / `maximum` / `range` /
/// `seek_lower_bound`) also add `C: Clone`. Mutation lives on [`Txn`], whose
/// mutators add `C: Ord + Clone, V: Clone`. Reads are `V`-bound-free and return `&V`.
pub struct Radix<C, V, A: Allocator = Global> {
  inner: Root<ArcKind, C, V, A>,
  /// Change slot for the empty (`None`-root) position — there is no node to listen
  /// on while the trie is empty. It is *per empty-epoch*: a run of consecutive empty
  /// versions shares one slot (so a watch armed on any of them sees the first insert),
  /// and a fresh slot begins each time the trie becomes empty again. A later version's
  /// `notify_changes_since` fires the *base* version's
  /// slot when the trie went from empty to non-empty.
  #[cfg(feature = "watch")]
  empty: NodeArc<WatchSlot, A>,
}

// O(1) clone — no `V: Clone` (the pointer is bumped, values are not touched).
impl<C, V, A: Allocator + Clone> Clone for Radix<C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
      #[cfg(feature = "watch")]
      empty: self.empty.clone(),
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
  #[cfg(not(feature = "watch"))]
  #[inline]
  pub const fn new() -> Self {
    Self::new_in(Global)
  }

  /// Creates an empty trie and its shared empty-position watch slot in `Global`.
  #[cfg(feature = "watch")]
  #[inline]
  pub fn new() -> Self {
    Self::new_in(Global)
  }
}

impl<C, V, A: Allocator> Radix<C, V, A> {
  /// Creates an empty trie with the given allocator. Storage is allocated on first insertion.
  #[cfg(not(feature = "watch"))]
  #[inline]
  pub const fn new_in(alloc: A) -> Self {
    Self {
      inner: Root::new_in(alloc),
    }
  }

  /// Creates an empty trie and allocates its shared empty-position slot in `alloc`.
  /// Arming a watch lazily allocates its event through the global allocator.
  #[cfg(feature = "watch")]
  #[inline]
  pub fn new_in(alloc: A) -> Self
  where
    A: Clone,
  {
    Self {
      empty: NodeArc::new_in(WatchSlot::new(), alloc.clone()),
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

  /// Opens a [`Txn`] — an owned working copy of this tree. Edit it freely with its
  /// `&mut self` mutators, then [`commit`](Txn::commit) it into the next immutable
  /// `Radix`. Opening a transaction is an `O(1)` structural-sharing clone; this
  /// tree is unaffected by anything the transaction does (and dropping the
  /// transaction without committing discards its edits).
  #[inline]
  #[must_use = "a Txn is an owned working copy with no effect until commit"]
  pub fn txn(&self) -> Txn<C, V, A>
  where
    A: Clone,
  {
    Txn {
      working: self.inner.clone(),
      #[cfg(feature = "watch")]
      base: self.inner.clone(),
      #[cfg(feature = "watch")]
      empty: self.empty.clone(),
    }
  }
}

impl<C, V, A: Allocator> Radix<C, V, A>
where
  C: Ord,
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
    self.inner.get::<K, _>(key.components())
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
    self.inner.ancestor::<K, _>(key.components(), true)
  }

  /// Returns the value of the deepest stored key that is a *strict* prefix of
  /// `key` (excludes an exact match).
  #[inline]
  pub fn strict_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.inner.ancestor::<K, _>(key.components(), false)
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

impl<C: Ord, V, A: Allocator + Clone> Radix<C, V, A> {
  /// Iterates `(key, value)` for every entry in the trie, in ascending key order,
  /// reconstructing each key as a `Vec` of its components.
  #[inline]
  #[must_use]
  pub fn iter(&self) -> Range<'_, C, V, A>
  where
    C: Clone,
  {
    Range {
      inner: self.inner.range(Bound::Unbounded, Bound::Unbounded),
    }
  }

  /// Iterates every key in the trie, in ascending key order, reconstructing each
  /// key as a `Vec` of its components.
  #[inline]
  #[must_use]
  pub fn keys(&self) -> Keys<'_, C, V, A>
  where
    C: Clone,
  {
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
      inner: self.inner.ancestors::<K, _>(key.components()),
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
      inner: self.inner.descendants::<K, _>(key.components()),
    }
  }

  /// Returns the smallest key (component lexicographic order) and its value, or
  /// `None` if the trie is empty.
  #[inline]
  pub fn minimum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    self.inner.minimum()
  }

  /// Returns the largest key (component lexicographic order) and its value, or
  /// `None` if the trie is empty.
  #[inline]
  pub fn maximum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    self.inner.maximum()
  }

  /// Iterates references to every value in the trie, in **reverse** key order
  /// (the mirror of [`values`](Radix::values)).
  #[inline]
  #[must_use]
  pub fn values_rev(&self) -> RevValues<'_, C, V, A> {
    RevValues {
      inner: self.inner.values_rev(),
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// **reverse** key order (the mirror of [`descendants`](Radix::descendants)).
  #[inline]
  #[must_use]
  pub fn descendants_rev<K>(&self, key: &K) -> RevDescendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    RevDescendants {
      inner: self.inner.descendants_rev::<K, _>(key.components()),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `range`, in
  /// ascending key order, reconstructing each key as a `Vec` of its components.
  ///
  /// Every [`Bound`] combination is honored on both ends:
  /// `Included`/`Excluded`/`Unbounded`.
  #[inline]
  #[must_use]
  pub fn range<K, R>(&self, range: R) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    R: RangeBounds<K>,
    C: Clone,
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
  #[must_use]
  pub fn seek_lower_bound<K>(&self, key: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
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
  #[must_use]
  pub fn descendants_inclusive<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Descendants {
      inner: self.inner.descendants_inclusive::<K, _>(key.components()),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `range`, in
  /// **descending** key order — the reverse of [`range`](Radix::range).
  #[inline]
  #[must_use]
  pub fn range_rev<K, R>(&self, range: R) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    R: RangeBounds<K>,
    C: Clone,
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
  #[must_use]
  pub fn seek_reverse_lower_bound<K>(&self, key: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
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
  #[must_use]
  pub fn walk_prefix<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    Range {
      inner: self.inner.prefix_entries::<K, _>(prefix.components(), true),
    }
  }

  /// The descending form of [`walk_prefix`](Radix::walk_prefix).
  #[inline]
  #[must_use]
  pub fn walk_prefix_rev<K>(&self, prefix: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    RevRange {
      inner: self
        .inner
        .prefix_entries_rev::<K, _>(prefix.components(), true),
    }
  }

  /// Iterates `(key, value)` for every *strict* descendant of `prefix`, ascending —
  /// the key-carrying form of [`descendants`](Radix::descendants).
  #[inline]
  #[must_use]
  pub fn walk_prefix_strict<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    Range {
      inner: self
        .inner
        .prefix_entries::<K, _>(prefix.components(), false),
    }
  }

  /// The descending form of [`walk_prefix_strict`](Radix::walk_prefix_strict).
  #[inline]
  #[must_use]
  pub fn walk_prefix_strict_rev<K>(&self, prefix: &K) -> RevRange<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    RevRange {
      inner: self
        .inner
        .prefix_entries_rev::<K, _>(prefix.components(), false),
    }
  }

  /// Iterates `(key, value)` for every stored key that is a prefix of `key`
  /// (inclusive), in root-to-`key` order — go-immutable-radix's `WalkPath`; the
  /// key-carrying form of [`ancestors`](Radix::ancestors).
  #[inline]
  #[must_use]
  pub fn walk_path<K>(&self, key: &K) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    PathEntries::new(self.inner.ancestor_entries::<K, _>(key.components()))
  }

  /// The reverse (`key`-to-root) form of [`walk_path`](Radix::walk_path).
  #[inline]
  #[must_use]
  pub fn walk_path_rev<K>(&self, key: &K) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    let mut entries = self.inner.ancestor_entries::<K, _>(key.components());
    entries.reverse();
    PathEntries::new(entries)
  }
}

impl<'a, C, V, A> IntoIterator for &'a Radix<C, V, A>
where
  C: Ord + Clone,
  A: Allocator + Clone,
{
  type Item = (Vec<C, A>, &'a V);
  type IntoIter = Range<'a, C, V, A>;

  #[inline]
  fn into_iter(self) -> Self::IntoIter {
    self.iter()
  }
}

// Builds a tree from `(key, value)` pairs whose key is a `Vec` of components,
// inserting through one transaction. A clean generic `FromIterator` over arbitrary
// `RadixKey` is not expressible (the item would have to name an associated type),
// so the owned `Vec<C>` key form is provided; for a borrowed-key bulk build, open a
// `txn` and `insert` each key.
impl<C, V> FromIterator<(Vec<C>, V)> for Radix<C, V, Global>
where
  C: Ord + Clone,
  V: Clone,
{
  fn from_iter<T: IntoIterator<Item = (Vec<C>, V)>>(iter: T) -> Self {
    let mut t = Self::new().txn();
    for (key, value) in iter {
      t.insert(key.as_slice(), value);
    }
    t.commit()
  }
}

/// An owned, mutable working copy of a [`Radix`] — go-immutable-radix's `Txn`.
///
/// A transaction holds an `O(1)` structural-sharing clone of the tree it was opened
/// from (via [`Radix::txn`]). Mutate it freely with its `&mut self` methods — they
/// edit the working copy in place (copy-on-write), so reads are read-your-writes —
/// then [`commit`](Txn::commit) it to obtain the next immutable [`Radix`]. The tree
/// the transaction was opened from is never affected; dropping a transaction without
/// committing simply discards its edits.
///
/// A transaction owns its working copy and shares the trie's allocator policy.
/// It is `Send + Sync` when `C`, `V` and `A` are all `Send + Sync`.
///
/// # Examples
///
/// ```
/// use iradix::sync::Radix;
///
/// let base: Radix<u8, u32> = Radix::new();
/// let mut txn = base.txn();
/// txn.insert(b"a".as_slice(), 1);
/// txn.insert(b"ab".as_slice(), 2);
/// assert_eq!(txn.get(b"a".as_slice()), Some(&1)); // read-your-writes
/// let tree = txn.commit();
/// assert_eq!(tree.len(), 2);
/// assert_eq!(base.len(), 0); // the source tree never changed
/// ```
pub struct Txn<C, V, A: Allocator = Global> {
  working: Root<ArcKind, C, V, A>,
  /// The version this transaction was opened from, kept so `commit` can decide the
  /// committed tree's empty-epoch slot (carry the base's, or open a fresh one). The
  /// replaced-node diff itself runs later, in `Radix::notify_changes_since`.
  #[cfg(feature = "watch")]
  base: Root<ArcKind, C, V, A>,
  /// The base version's empty-position slot. `commit` carries it into the committed
  /// tree while the empty-epoch is unbroken (see `Radix::notify_changes_since`).
  #[cfg(feature = "watch")]
  empty: NodeArc<WatchSlot, A>,
}

impl<C, V, A: Allocator> Txn<C, V, A> {
  /// Returns the allocator used for the working copy and its returned buffers.
  #[inline]
  pub const fn allocator(&self) -> &A {
    self.working.allocator()
  }

  /// Returns the number of values currently in the working copy.
  #[inline]
  pub const fn len(&self) -> usize {
    self.working.len()
  }

  /// Returns `true` if the working copy holds no values.
  #[inline]
  pub const fn is_empty(&self) -> bool {
    self.working.is_empty()
  }

  /// Removes every value from the working copy, resetting it to empty.
  #[inline]
  pub fn clear(&mut self) {
    self.working.clear();
  }

  /// Consumes the transaction and returns the next immutable [`Radix`] holding all
  /// committed edits.
  ///
  /// Committing builds the next tree only; it fires **no** `watch` events. With the
  /// `watch` feature, publishing follows **commit → publish → notify**: after the
  /// returned tree wins publication (e.g. a successful compare-and-swap), call
  /// `Radix::notify_changes_since` against the version this transaction was opened
  /// from — or fold the publish and notify together with `Radix::publish_to`. A
  /// committed-then-discarded tree (a lost CAS) must NOT notify.
  #[cfg(not(feature = "watch"))]
  #[inline]
  #[must_use = "returns the new tree holding the committed edits"]
  pub fn commit(self) -> Radix<C, V, A> {
    Radix {
      inner: self.working,
    }
  }
}

impl<C, V, A: Allocator> Txn<C, V, A>
where
  C: Ord,
{
  /// Returns a reference to the value stored at exactly `key` in the working copy,
  /// if any (read-your-writes).
  #[inline]
  pub fn get<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.get::<K, _>(key.components())
  }

  /// Returns `true` if a value is stored at exactly `key` in the working copy.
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
    self.working.ancestor::<K, _>(key.components(), true)
  }

  /// Returns the value of the deepest stored key that is a *strict* prefix of
  /// `key` (excludes an exact match).
  #[inline]
  pub fn strict_ancestor<K>(&self, key: &K) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.ancestor::<K, _>(key.components(), false)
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

impl<C: Ord, V, A: Allocator + Clone> Txn<C, V, A> {
  /// Iterates references to every value in the working copy, in key order.
  #[inline]
  pub fn values(&self) -> Values<'_, C, V, A> {
    Values {
      inner: self.working.values(),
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
      inner: self.working.ancestors::<K, _>(key.components()),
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
      inner: self.working.descendants::<K, _>(key.components()),
    }
  }

  /// Iterates references to the values of every descendant of `key`, **including
  /// the value at `key` itself** — the node-inclusive form of
  /// [`descendants`](Txn::descendants).
  #[inline]
  pub fn descendants_inclusive<K>(&self, key: &K) -> Descendants<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    Descendants {
      inner: self.working.descendants_inclusive::<K, _>(key.components()),
    }
  }

  /// Iterates `(key, value)` for every entry having `prefix` as a prefix,
  /// **inclusive** of the value at `prefix` (go-immutable-radix's `WalkPrefix`).
  #[inline]
  #[must_use]
  pub fn walk_prefix<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    Range {
      inner: self
        .working
        .prefix_entries::<K, _>(prefix.components(), true),
    }
  }

  /// Iterates `(key, value)` for every *strict* descendant of `prefix`, ascending.
  #[inline]
  #[must_use]
  pub fn walk_prefix_strict<K>(&self, prefix: &K) -> Range<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    Range {
      inner: self
        .working
        .prefix_entries::<K, _>(prefix.components(), false),
    }
  }

  /// Iterates `(key, value)` for every stored key that is a prefix of `key`
  /// (inclusive), in root-to-`key` order (go-immutable-radix's `WalkPath`).
  #[inline]
  #[must_use]
  pub fn walk_path<K>(&self, key: &K) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
    C: Clone,
  {
    PathEntries::new(self.working.ancestor_entries::<K, _>(key.components()))
  }
}

impl<C, V, A: Allocator + Clone> Txn<C, V, A>
where
  C: Ord + Clone,
  V: Clone,
{
  /// Inserts `value` at `key` in the working copy, returning the previous value if
  /// the key was set.
  pub fn insert<K>(&mut self, key: &K, value: V) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.insert::<K, _>(key.components(), value)
  }

  /// Removes and returns the value at exactly `key` in the working copy, if any.
  pub fn remove<K>(&mut self, key: &K) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.remove::<K, _>(key.components())
  }

  /// Deletes the value at exactly `key` in the working copy, preserving any
  /// surviving strict descendants, and returns `true` iff a value was removed.
  ///
  /// Unlike [`remove`](Self::remove), this discards the removed value without
  /// cloning it even when the matched node is shared with an earlier snapshot —
  /// only retained ancestors on the copied path may be cloned by copy-on-write,
  /// as in every mutator. Like `remove`, an absent key performs no copy-on-write
  /// and preserves structural sharing.
  pub fn delete_exact<K>(&mut self, key: &K) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.delete_exact::<K, _>(key.components())
  }

  /// Inserts, replaces in place, or removes the entry at `key` in a single lazy trie
  /// descent by applying `f` to the current value (`Option<V>`).
  ///
  /// - `f(None) -> None`: no-op; performs zero copy-on-write and preserves structural sharing.
  /// - `f(None) -> Some(v)`: inserts `v` (same path-splitting semantics as [`insert`](Self::insert)).
  /// - `f(Some(old)) -> Some(new)`: replaces `old` in place without unlinking or re-splitting
  ///   edges; when the target node is uniquely owned (refcount 1), `old` is moved into `f`
  ///   without cloning.
  /// - `f(Some(old)) -> None`: removes the entry and re-compresses the path (same semantics
  ///   as [`remove`](Self::remove)).
  ///
  /// # Panic safety
  ///
  /// Strong exception safety holds if `C`/`V` `Clone`/`Ord`, `f(None)`, or a
  /// shared-node `f(Some(old))` panics (the working copy and `len` remain unchanged).
  /// On a uniquely owned target node (refcount 1), `old` is moved into `f(Some(old))`
  /// without cloning so in-place copy-on-write values preserve refcount 1; if `f` panics
  /// after taking `old`, the entry is cleanly removed and the working copy remains
  /// canonical with an accurate `len` (basic exception guarantee). Panics before
  /// mutating the working copy if `f(None)` mutates an aliased interior-mutable key
  /// component in a way that invalidates the insertion or split order.
  pub fn upsert_with<K, F>(&mut self, key: &K, f: F)
  where
    K: RadixKey<Owned = C> + ?Sized,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    self.working.upsert_with::<K, _, _>(key.components(), f);
  }

  /// Removes every *strict* descendant of `key` (the value at `key`, if any, is
  /// kept). Returns the number of values removed. Clones no *removed* value — only
  /// the copy-on-write path to `key` may be duplicated, as in every mutator.
  pub fn remove_descendants<K>(&mut self, key: &K) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self
      .working
      .remove_descendants::<K, _, _>(|| key.components())
  }

  /// Removes every *strict* descendant of `key` and returns their values (the
  /// value at `key`, if any, is kept). Clones values out before unlinking.
  pub fn drain_descendants<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self
      .working
      .drain_descendants::<K, _, _>(|| key.components())
  }

  /// Removes the value at `key` **and** every strict descendant (node-inclusive;
  /// go-immutable-radix's `DeletePrefix`), returning the number of values removed.
  ///
  /// Contrast [`remove_descendants`](Txn::remove_descendants), which keeps the
  /// value stored at `key` itself. Clones no *removed* value — only retained
  /// ancestors on the copied path may be cloned by copy-on-write, as in every
  /// mutator.
  pub fn delete_prefix<K>(&mut self, key: &K) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.delete_prefix::<K, _, _>(|| key.components())
  }

  /// Removes the value at `key` **and** every strict descendant (node-inclusive)
  /// and returns their values in ascending key order (the value at `key` itself,
  /// if any, first). Clones values out before unlinking.
  pub fn drain_prefix<K>(&mut self, key: &K) -> Vec<V, A>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.working.drain_prefix::<K, _, _>(|| key.components())
  }
}

/// Iterator over references to every value in a [`Radix`], in key order.
///
/// Created by [`Radix::values`] and [`Txn::values`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Values<'a, C, V, A: Allocator = Global> {
  inner: ExactValueIter<'a, ArcKind, C, V, A>,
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
/// Created by [`Radix::ancestors`] and [`Txn::ancestors`].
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
  inner: ValueIter<'a, ArcKind, C, V, A>,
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
  inner: ExactRevValueIter<'a, ArcKind, C, V, A>,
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
  inner: RevValueIter<'a, ArcKind, C, V, A>,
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
  inner: RangeIter<'a, ArcKind, C, V, A>,
}

impl<C: Clone, V, A: Allocator + Clone> Clone for Range<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Ord + Clone + fmt::Debug, V: fmt::Debug, A: Allocator + Clone> fmt::Debug
  for Range<'_, C, V, A>
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Range").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator + Clone> Iterator for Range<'a, C, V, A>
where
  C: Ord + Clone,
{
  type Item = (Vec<C, A>, &'a V);

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next()
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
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

impl<C, V, A: Allocator + Clone> DoubleEndedIterator for Range<'_, C, V, A>
where
  C: Ord + Clone,
{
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

impl<C, V, A: Allocator + Clone> FusedIterator for Range<'_, C, V, A> where C: Ord + Clone {}

/// Iterator over `(key, value)` entries within a range, in **descending** key order
/// (the reverse of [`Range`]).
///
/// Created by [`Radix::range_rev`], [`Radix::seek_reverse_lower_bound`],
/// [`Radix::walk_prefix_rev`], and [`Radix::walk_prefix_strict_rev`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct RevRange<'a, C, V, A: Allocator = Global> {
  inner: RevRangeIter<'a, ArcKind, C, V, A>,
}

impl<C: Clone, V, A: Allocator + Clone> Clone for RevRange<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: Ord + Clone + fmt::Debug, V: fmt::Debug, A: Allocator + Clone> fmt::Debug
  for RevRange<'_, C, V, A>
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("RevRange").field(&DebugIter(self)).finish()
  }
}

impl<'a, C, V, A: Allocator + Clone> Iterator for RevRange<'a, C, V, A>
where
  C: Ord + Clone,
{
  type Item = (Vec<C, A>, &'a V);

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

impl<C, V, A: Allocator + Clone> FusedIterator for RevRange<'_, C, V, A> where C: Ord + Clone {}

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

impl<C: Ord + Clone + fmt::Debug, V, A: Allocator + Clone> fmt::Debug for Keys<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("Keys").field(&DebugIter(self)).finish()
  }
}

impl<C, V, A: Allocator + Clone> Iterator for Keys<'_, C, V, A>
where
  C: Ord + Clone,
{
  type Item = Vec<C, A>;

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
  C: Ord + Clone,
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

impl<C, V, A: Allocator + Clone> FusedIterator for Keys<'_, C, V, A> where C: Ord + Clone {}

/// The owned `(key, value)` entry a [`PathEntries`] iterator yields.
type PathEntry<'a, C, V, A> = (Vec<C, A>, &'a V);

/// Iterator over `(key, value)` entries along a root-to-`key` path — the stored keys
/// that are prefixes of the query key.
///
/// Created by [`Radix::walk_path`] (ascending) and [`Radix::walk_path_rev`]
/// (descending).
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct PathEntries<'a, C, V, A: Allocator = Global> {
  inner: <Vec<PathEntry<'a, C, V, A>, A> as IntoIterator>::IntoIter,
}

impl<'a, C, V, A: Allocator> PathEntries<'a, C, V, A> {
  #[inline]
  fn new(entries: Vec<PathEntry<'a, C, V, A>, A>) -> Self {
    Self {
      inner: entries.into_iter(),
    }
  }

  /// Returns the remaining unyielded `(key, value)` entries in iteration order.
  #[inline]
  #[must_use]
  pub fn as_slice(&self) -> &[(Vec<C, A>, &'a V)] {
    self.inner.as_slice()
  }
}

impl<C: Clone, V, A: Allocator + Clone> Clone for PathEntries<'_, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
    }
  }
}

impl<C: fmt::Debug, V: fmt::Debug, A: Allocator> fmt::Debug for PathEntries<'_, C, V, A> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("PathEntries")
      .field(&self.as_slice())
      .finish()
  }
}

impl<'a, C, V, A: Allocator> Iterator for PathEntries<'a, C, V, A> {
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

impl<C, V, A: Allocator> DoubleEndedIterator for PathEntries<'_, C, V, A> {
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

impl<C, V, A: Allocator> ExactSizeIterator for PathEntries<'_, C, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<C, V, A: Allocator> FusedIterator for PathEntries<'_, C, V, A> {}

#[cfg(test)]
mod tests;
