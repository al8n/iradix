//! The shared persistent-radix algorithm core.
//!
//! Everything here is generic over the [`archery::SharedPointerKind`] `P` and is
//! `pub(crate)` only: `archery` is confined to this module and never appears in any
//! public signature. The two public faces ([`crate::unsync`] / [`crate::sync`])
//! each fix `P` (`RcK` / `ArcK`, or `ArcTK` under the `triomphe` feature) and
//! re-expose this surface bound-minimized.
//!
//! # Panic safety
//!
//! The mutators give the strong exception guarantee against a panicking user
//! `Clone` / `Ord` / `PartialEq`: each does its panic-capable work before any
//! irreversible structural change and adjusts `len` only at the infallible
//! take/unlink point, so an unwind leaves the trie and `len` consistent and never
//! drops a value being returned. Post-commit re-compression performs no user
//! `Clone`/`Ord` (it MOVES labels), so it cannot unwind on user code. For
//! `upsert_with`, the same strong guarantee holds for `Clone`/`Ord`/`PartialEq`,
//! `f(None)`, and shared-node `f(Some(old))`; on a uniquely owned target node
//! (`rc == 1`), `old` is moved into `f(Some(old))` without cloning (preserving
//! refcount 1 for in-place copy-on-write values), so if `f` panics after taking
//! `old`, the entry is cleanly removed while unwind guards keep `len` exact and
//! the trie canonical (basic exception guarantee). Two failure modes are out of
//! scope (see the crate docs): panicking `Drop` (it aborts while unwinding) and
//! allocation failure (it aborts via the alloc-error handler, not an unwind), so
//! neither can corrupt the trie by returning mid-operation.

use std::vec::Vec;

use core::{cmp::Ordering, ops::Bound};

use archery::{SharedPointer, SharedPointerKind};
use smallvec::SmallVec;

use crate::RadixKey;

/// Inline component capacity of an edge label. A path-compressed label at or under
/// this length lives in the parent node's allocation with no separate heap buffer;
/// a longer label spills to the heap. Chosen so the common short radix labels stay
/// inline without bloating a node with rarely-filled slots.
const LABEL_INLINE: usize = 16;

/// Fanout above which a node keeps a packed first-component index (see
/// [`Node::firsts`]). At or under it, binary-searching the edges directly touches
/// only a cache line or two anyway, so the index would buy nothing — skipping it
/// keeps the common small node leaner and its copy-on-write clone free of the
/// index allocation.
const FIRSTS_THRESHOLD: usize = 8;

/// A path-compressed edge label: inline for the short common case (see
/// [`LABEL_INLINE`]), heap-backed once it spills. Derefs to `[C]`, so every
/// slice-based walk (`match_prefix`, `common_len`, indexing, `split_at`) is unchanged.
pub(crate) type Label<C> = SmallVec<[C; LABEL_INLINE]>;

/// A node's sorted child edges. A plain `Vec`, not an inline-capacity `SmallVec`:
/// an inline slot enlarges *every* node and puts a spilled-or-inline branch in
/// front of each child access, which measurably slows full-trie iteration and the
/// descent loops.
pub(crate) type Children<P, C, V> = Vec<Edge<P, C, V>>;

/// A subtree root paired with its reconstructed key, as returned by
/// [`Node::prefix_seed`].
type PrefixRoot<'a, P, C, V> = (&'a Node<P, C, V>, Vec<C>);

/// How a node's `firsts` index must change for a child insertion, as computed by
/// [`Node::firsts_with_inserted`] ahead of the children splice: unchanged (fanout
/// stays under the threshold), replaced by a freshly built index (the insert
/// crosses the threshold), or spliced in place with one component (already
/// indexed). Applying it after the splice needs only moves and abort-on-OOM
/// allocation, keeping the fallible work ahead of the irreversible mutation.
enum FirstsUpdate<C> {
  Keep,
  Build(Vec<C>),
  Splice(C),
}

/// Outcome of [`Node::upsert_with`], used by ancestors to decide whether to
/// copy-on-write or re-compress and by [`Root::upsert_with`] to update `len`
/// only after all fallible copy-on-write work succeeds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpsertOutcome {
  Unchanged,
  Inserted,
  Replaced,
  Removed,
}

/// Decrements `*len` if `f(Some(old))` unwinds after taking `node.value` in
/// place on a uniquely owned target node. Disarmed via [`core::mem::forget`]
/// on normal return.
struct DecLenOnUnwind<'a>(&'a mut usize);

impl Drop for DecLenOnUnwind<'_> {
  fn drop(&mut self) {
    *self.0 -= 1;
  }
}

/// Restores canonical shape at `node.children[index]` when an in-place
/// `upsert_with` beneath a uniquely owned ancestor removes a value or unwinds
/// after taking one. Disarmed via [`core::mem::forget`] when no removal occurs.
struct NormalizeOnUnwind<'a, P, C, V>
where
  C: Clone,
  V: Clone,
  P: SharedPointerKind,
{
  node: &'a mut Node<P, C, V>,
  index: usize,
}

impl<P, C, V> Drop for NormalizeOnUnwind<'_, P, C, V>
where
  C: Clone,
  V: Clone,
  P: SharedPointerKind,
{
  fn drop(&mut self) {
    normalize_child(self.node, self.index);
    debug_assert!(self.node.firsts_shape_ok());
  }
}

#[cfg(feature = "watch")]
pub(crate) use watch::WatchSlot;

#[cfg(feature = "watch")]
mod watch;

/// An edge from a parent node to a child, carrying the path-compressed label.
///
/// The label lives in the parent (edge-in-parent), so splitting an edge never
/// rewrites the child subtree's stored values — it only re-labels the edge and
/// reparents the existing (shared) child.
pub(crate) struct Edge<P, C, V>
where
  P: SharedPointerKind,
{
  pub(crate) label: Label<C>,
  pub(crate) child: SharedPointer<Node<P, C, V>, P>,
}

// `SharedPointer::make_mut` requires the pointee to be `Clone`; a clone is taken
// only when a node is shared between versions (refcount > 1), i.e. on a real copy-
// on-write of that path.
impl<P, C, V> Clone for Edge<P, C, V>
where
  C: Clone,
  P: SharedPointerKind,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      label: self.label.clone(),
      child: self.child.clone(),
    }
  }
}

/// A node in the trie. Values are stored inline as `Option<V>`; child edges and the
/// wide-node packed first-component index live inline as `Vec` so lookups stay
/// single-hop with no extra pointer indirection.
pub(crate) struct Node<P, C, V>
where
  P: SharedPointerKind,
{
  pub(crate) value: Option<V>,
  pub(crate) children: Children<P, C, V>,
  /// Packed first components of the child edges, populated only when
  /// `children.len() > FIRSTS_THRESHOLD`.
  ///
  /// Invariant: empty iff `children.len() <= FIRSTS_THRESHOLD`; otherwise
  /// `firsts.len() == children.len()` and `firsts[i] == children[i].label[0]`.
  pub(crate) firsts: Vec<C>,
  /// This version's change channel. A copy-on-write clone makes a *fresh* slot (a
  /// new version is a new channel); the old node keeps its own, fired when the
  /// publish-time structural diff sees it replaced.
  #[cfg(feature = "watch")]
  pub(crate) watch: WatchSlot,
}

impl<P, C, V> Clone for Node<P, C, V>
where
  C: Clone,
  V: Clone,
  P: SharedPointerKind,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      value: self.value.clone(),
      children: self.children.clone(),
      firsts: self.firsts.clone(),
      // A COW clone is a new version of this node, so it gets a fresh change
      // channel; the original keeps its own, fired when a publish replaces it.
      #[cfg(feature = "watch")]
      watch: WatchSlot::new(),
    }
  }
}

impl<P, C, V> Node<P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  pub(crate) const fn new() -> Self {
    Self {
      value: None,
      children: Vec::new(),
      firsts: Vec::new(),
      #[cfg(feature = "watch")]
      watch: WatchSlot::new(),
    }
  }

  #[inline]
  pub(crate) const fn leaf(value: V) -> Self {
    Self {
      value: Some(value),
      children: Vec::new(),
      firsts: Vec::new(),
      #[cfg(feature = "watch")]
      watch: WatchSlot::new(),
    }
  }

  #[inline]
  const fn with_children(value: Option<V>, children: Children<P, C, V>) -> Self {
    Self {
      value,
      children,
      firsts: Vec::new(),
      #[cfg(feature = "watch")]
      watch: WatchSlot::new(),
    }
  }

  /// Clones this node's child edges and `firsts` index with a caller-supplied
  /// `value` (and a fresh change slot under `watch`), without cloning `self.value`.
  #[inline]
  fn clone_with_value(&self, value: Option<V>) -> Self
  where
    C: Clone,
  {
    Self {
      value,
      children: self.children.clone(),
      firsts: self.firsts.clone(),
      #[cfg(feature = "watch")]
      watch: WatchSlot::new(),
    }
  }

  #[inline]
  pub(crate) fn children(&self) -> &[Edge<P, C, V>] {
    &self.children
  }

  #[inline]
  pub(crate) fn children_mut(&mut self) -> &mut [Edge<P, C, V>] {
    &mut self.children
  }

  /// Inserts a child edge at `insert_at` and applies the precomputed `firsts` update.
  #[inline]
  fn insert_child_edge(&mut self, insert_at: usize, edge: Edge<P, C, V>, update: FirstsUpdate<C>) {
    self.children.insert(insert_at, edge);
    match update {
      FirstsUpdate::Keep => {}
      FirstsUpdate::Build(packed) => self.firsts = packed,
      FirstsUpdate::Splice(first) => self.firsts.insert(insert_at, first),
    }
  }

  /// Removes child edge `i` and restores the `firsts` invariant (dropping the index
  /// buffer once fanout falls back to `<= FIRSTS_THRESHOLD`). Runs no user code
  /// (`C` clone / `Ord`), so it is safe in the post-commit no-unwind zone shared
  /// with [`normalize_child`].
  #[inline]
  fn remove_child_edge(&mut self, i: usize) {
    self.children.remove(i);
    if self.children.len() <= FIRSTS_THRESHOLD {
      self.firsts = Vec::new();
    } else if !self.firsts.is_empty() {
      self.firsts.remove(i);
    }
  }

  /// Counts values stored in this subtree (this node plus all descendants).
  pub(crate) fn count(&self) -> usize {
    let mut total = usize::from(self.value.is_some());
    for edge in &self.children {
      total += edge.child.count();
    }
    total
  }

  /// The structure-only slice of the `firsts` invariant — threshold and length
  /// agreement. Runs NO user code.
  fn firsts_shape_ok(&self) -> bool {
    if self.firsts.is_empty() {
      self.children.len() <= FIRSTS_THRESHOLD
    } else {
      self.children.len() > FIRSTS_THRESHOLD && self.firsts.len() == self.children.len()
    }
  }

  /// Whether the packed first-component index fully matches `children` (test-only).
  #[cfg(test)]
  fn firsts_synced(&self) -> bool
  where
    C: PartialEq,
  {
    self.firsts_shape_ok()
      && (self.firsts.is_empty()
        || core::iter::zip(&self.firsts, &self.children)
          .all(|(first, edge)| edge.label.first() == Some(first)))
  }

  /// The `firsts` change required for inserting at `i` an edge whose label
  /// begins with `first`, computed *before* the children splice so that every
  /// user-`Clone`-capable step precedes the irreversible mutation.
  fn firsts_with_inserted(&self, i: usize, first: C) -> FirstsUpdate<C>
  where
    C: Clone,
  {
    let new_len = self.children.len() + 1;
    if new_len <= FIRSTS_THRESHOLD {
      return FirstsUpdate::Keep;
    }
    if self.firsts.is_empty() {
      // Crossing the threshold: build the index from the edges, with the new
      // component already in place.
      let mut packed = Vec::with_capacity(new_len);
      packed.extend(self.children[..i].iter().map(|edge| edge.label[0].clone()));
      packed.push(first);
      packed.extend(self.children[i..].iter().map(|edge| edge.label[0].clone()));
      FirstsUpdate::Build(packed)
    } else {
      FirstsUpdate::Splice(first)
    }
  }

  /// Checks the canonical (path-compressed) invariants for a subtree rooted here:
  /// no edge label is empty, the first-component mirror is in sync, and no
  /// non-root node is a redundant valueless single-child node. `is_root` exempts
  /// the root, which is never merged.
  #[cfg(test)]
  pub(crate) fn is_canonical(&self, is_root: bool) -> bool
  where
    C: PartialEq,
  {
    if !is_root && self.value.is_none() && self.children.len() == 1 {
      return false;
    }
    if !self.firsts_synced() {
      return false;
    }
    for edge in &self.children {
      if edge.label.is_empty() || !edge.child.is_canonical(false) {
        return false;
      }
    }
    true
  }
}

impl<P, C, V> Node<P, C, V>
where
  C: Ord,
  P: SharedPointerKind,
{
  /// Binary-searches for the edge whose label begins with a stored `first`
  /// component (stored-vs-stored, via `C: Ord`) — through the packed
  /// first-component index where one exists (wide nodes), directly over the few
  /// edges otherwise.
  ///
  /// `Ok(i)` indexes the matching edge; `Err(i)` is the insertion point that
  /// keeps `children` sorted by first component. Used by the ordered / seed paths,
  /// where the query component is already an owned `C`.
  #[inline]
  pub(crate) fn child_index(&self, first: &C) -> Result<usize, usize> {
    if self.firsts.is_empty() {
      self
        .children
        .binary_search_by(|edge| edge.label[0].cmp(first))
    } else {
      self.firsts.binary_search(first)
    }
  }

  /// Binary-searches for the edge whose label begins with a **walked** component,
  /// comparing a stored owned first component against the walked one via
  /// [`K::compare`](RadixKey::compare) — the descent step (`first` borrows from
  /// the key being looked up, and `K::Owned == C`). Uses the packed
  /// first-component index where one exists, the edges directly otherwise.
  ///
  /// `Ok(i)` indexes the matching edge; `Err(i)` is the insertion point. Consistent
  /// with [`child_index`](Self::child_index) because `compare` agrees with `Owned: Ord`.
  #[inline]
  pub(crate) fn child_index_cmp<K>(&self, first: K::Component<'_>) -> Result<usize, usize>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    if self.firsts.is_empty() {
      self
        .children
        .binary_search_by(|edge| K::compare(&edge.label[0], first.clone()))
    } else {
      self
        .firsts
        .binary_search_by(|stored| K::compare(stored, first.clone()))
    }
  }

  /// Returns a reference to the value stored at exactly the components yielded by
  /// `key`, if any. Zero allocation: `key` is walked lazily.
  pub(crate) fn get<'k, K, I>(&self, key: I) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        return node.value.as_ref();
      };
      let i = node.child_index_cmp::<K>(first.clone()).ok()?;
      let edge = &node.children()[i];
      // One label deref per level: the walk below reuses the slice.
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared != label.len() {
        return None;
      }
      node = &edge.child;
    }
  }

  /// Returns the value of the deepest stored key that is a prefix of `key`. When
  /// `inclusive`, an exact match counts as its own ancestor.
  pub(crate) fn ancestor<'k, K, I>(&self, key: I, inclusive: bool) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    let mut deepest: Option<&V> = None;
    loop {
      let exhausted = key.peek().is_none();
      if (inclusive || !exhausted)
        && let Some(v) = node.value.as_ref()
      {
        deepest = Some(v);
      }
      let Some(first) = key.peek() else {
        return deepest;
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return deepest;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared != label.len() {
        // diverged inside this edge: nothing deeper can match
        return deepest;
      }
      node = &edge.child;
    }
  }

  /// Collects references to the values of every stored key that is a prefix of
  /// `key`, inclusive of an exact match, in root-to-`key` order.
  pub(crate) fn ancestors<'k, K, I>(&self, key: I) -> Vec<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut found = Vec::new();
    let mut node = self;
    let mut key = key.peekable();
    loop {
      if let Some(v) = node.value.as_ref() {
        found.push(v);
      }
      let Some(first) = key.peek() else { break };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        break;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared != label.len() {
        break;
      }
      node = &edge.child;
    }
    found
  }

  /// Collects `(key, value)` for every stored key that is a prefix of `key`,
  /// inclusive of an exact match, in root-to-`key` (ascending) order — the
  /// key-carrying form of [`ancestors`](Self::ancestors).
  pub(crate) fn ancestor_entries<'k, K, I>(&self, key: I) -> Vec<(Vec<C>, &V)>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let mut found = Vec::new();
    let mut acc: Vec<C> = Vec::new();
    let mut node = self;
    let mut key = key.peekable();
    loop {
      if let Some(v) = node.value.as_ref() {
        found.push((dup_key::<C>(&acc), v));
      }
      let Some(first) = key.peek() else { break };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        break;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared != label.len() {
        break;
      }
      extend_key::<C>(&mut acc, label);
      node = &edge.child;
    }
    found
  }

  /// Iterates references to every value in this subtree, in key order.
  #[inline]
  pub(crate) fn value_iter(&self) -> ValueIter<'_, P, C, V> {
    ValueIter::from_stack(std::vec![self])
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// key order.
  #[inline]
  pub(crate) fn descendant_iter<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    // `ValueIter` pops from the back, so the seed roots (collected in ascending
    // first-component order) are reversed to make the smallest subtree pop first.
    let mut roots = self.descendant_roots::<K, _>(key);
    roots.reverse();
    ValueIter::from_stack(roots)
  }

  /// Returns the subtree roots whose union is exactly the *strict* descendants of
  /// `key` (the value at `key` itself is excluded).
  fn descendant_roots<'k, K, I>(&self, key: I) -> Vec<&Node<P, C, V>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        // key ends exactly at `node`: descendants are everything strictly below.
        return node.children().iter().map(|edge| &*edge.child).collect();
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return Vec::new();
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared == label.len() {
        node = &edge.child;
      } else if key.peek().is_none() {
        // key ends mid-edge: the whole child subtree is strict descendants.
        return std::vec![&*edge.child];
      } else {
        return Vec::new();
      }
    }
  }

  /// Returns the smallest key in this subtree (component lexicographic order) and
  /// its value. A node's own value precedes all its descendants, so the minimum is
  /// found by taking each node's value if present, else descending into its
  /// smallest (first) child.
  fn minimum(&self) -> Option<(Vec<C>, &V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C> = Vec::new();
    loop {
      if let Some(v) = node.value.as_ref() {
        return Some((key, v));
      }
      let edge = node.children().first()?;
      extend_key::<C>(&mut key, &edge.label);
      node = &edge.child;
    }
  }

  /// Returns the largest key in this subtree (component lexicographic order) and
  /// its value. Every descendant outranks a node's own value, so the maximum lives
  /// in the largest (last) child whenever one exists, and is a node's own value
  /// only at a childless leaf.
  fn maximum(&self) -> Option<(Vec<C>, &V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C> = Vec::new();
    loop {
      match node.children().last() {
        Some(edge) => {
          extend_key::<C>(&mut key, &edge.label);
          node = &edge.child;
        }
        None => return node.value.as_ref().map(|v| (key, v)),
      }
    }
  }

  /// Iterates references to every value in this subtree, in reverse key order.
  #[inline]
  fn rev_value_iter(&self) -> RevValueIter<'_, P, C, V> {
    RevValueIter::from_nodes(std::vec![self])
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// reverse key order.
  #[inline]
  fn descendant_rev_iter<'k, K, I>(&self, key: I) -> RevValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    RevValueIter::from_nodes(self.descendant_roots::<K, _>(key))
  }

  /// Builds an ascending cursor over the entries whose key lies within
  /// `[lower, upper]` (each end honoring its [`Bound`] kind). The lower bound is
  /// resolved eagerly here (descending the trie and seeding only the subtrees at
  /// or past it); the upper bound is checked lazily as the cursor advances.
  fn range_iter(&self, lower: Bound<Vec<C>>, upper: Bound<Vec<C>>) -> RangeIter<'_, P, C, V>
  where
    C: Clone,
  {
    let mut stack = Vec::new();
    match &lower {
      Bound::Unbounded => stack.push(RangeFrame::Node {
        node: self,
        key: Vec::new(),
      }),
      Bound::Included(lb) => seed_lower(&mut stack, self, Vec::new(), lb, true),
      Bound::Excluded(lb) => seed_lower(&mut stack, self, Vec::new(), lb, false),
    }
    RangeIter {
      stack,
      upper,
      done: false,
    }
  }

  /// Builds a *descending* cursor over the entries whose key lies within
  /// `[lower, upper]` (the mirror of [`range_iter`](Self::range_iter)). The upper
  /// bound is resolved eagerly (via [`seed_upper`], seeding only the subtrees at or
  /// below it); the lower bound is checked lazily as the cursor advances downward.
  fn rev_range_iter(&self, lower: Bound<Vec<C>>, upper: Bound<Vec<C>>) -> RevRangeIter<'_, P, C, V>
  where
    C: Clone,
  {
    let mut stack = Vec::new();
    match &upper {
      Bound::Unbounded => stack.push(RangeFrame::Node {
        node: self,
        key: Vec::new(),
      }),
      Bound::Included(ub) => seed_upper(&mut stack, self, Vec::new(), ub, true),
      Bound::Excluded(ub) => seed_upper(&mut stack, self, Vec::new(), ub, false),
    }
    RevRangeIter {
      stack,
      lower,
      done: false,
    }
  }

  /// Descends to the node whose subtree is exactly the keys having `key` as a
  /// prefix (inclusive of the key itself): the node reached when `key` is fully
  /// consumed at a node boundary, or the child at the far end of the edge when
  /// `key` ends mid-edge. `None` if no key has `key` as a prefix.
  fn prefix_node<'k, K, I>(&self, key: I) -> Option<&Node<P, C, V>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        return Some(node);
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return None;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared == label.len() {
        node = &edge.child;
      } else if key.peek().is_none() {
        // `key` ends mid-edge: the whole child subtree carries the prefix.
        return Some(&edge.child);
      } else {
        return None;
      }
    }
  }

  /// Iterates references to the values of every descendant of `key` **including the
  /// value at `key` itself**, in key order (the node-inclusive mirror of
  /// [`descendant_iter`](Self::descendant_iter)).
  #[inline]
  fn descendant_iter_inclusive<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.prefix_node::<K, _>(key) {
      Some(node) => ValueIter::from_stack(std::vec![node]),
      None => ValueIter::empty(),
    }
  }

  /// Returns the subtree roots (with their reconstructed keys, in ascending key
  /// order) whose union is the entries having `key` as a prefix: node-`inclusive`
  /// yields the single prefix node; strict yields its children (the value at the
  /// prefix key is excluded). Empty if no stored key has `key` as a prefix. The
  /// key-carrying, inclusive-capable form of [`descendant_roots`](Self::descendant_roots).
  fn prefix_seed<'k, K, I>(&self, key: I, inclusive: bool) -> Vec<PrefixRoot<'_, P, C, V>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let mut node = self;
    let mut acc: Vec<C> = Vec::new();
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        // `key` ends exactly at `node`.
        if inclusive {
          return std::vec![(node, acc)];
        }
        return node
          .children()
          .iter()
          .map(|edge| {
            let mut k = dup_key::<C>(&acc);
            extend_key::<C>(&mut k, &edge.label);
            (&*edge.child, k)
          })
          .collect();
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return Vec::new();
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared == label.len() {
        extend_key::<C>(&mut acc, label);
        node = &edge.child;
      } else if key.peek().is_none() {
        // `key` ends mid-edge: the whole child subtree carries the prefix, and its
        // key strictly extends `key`, so inclusive and strict agree here.
        let mut k = dup_key::<C>(&acc);
        extend_key::<C>(&mut k, label);
        return std::vec![(&*edge.child, k)];
      } else {
        return Vec::new();
      }
    }
  }

  /// Forward `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), in ascending key order.
  fn prefix_range_iter<'k, K, I>(&self, key: I, inclusive: bool) -> RangeIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    // `RangeIter` pops from the top, so push the ascending roots largest-first —
    // the smallest is expanded first, giving ascending output.
    let mut stack = Vec::new();
    for (node, k) in self.prefix_seed::<K, _>(key, inclusive).into_iter().rev() {
      stack.push(RangeFrame::Node { node, key: k });
    }
    RangeIter {
      stack,
      upper: Bound::Unbounded,
      done: false,
    }
  }

  /// Reverse `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), in descending key order.
  fn prefix_rev_range_iter<'k, K, I>(&self, key: I, inclusive: bool) -> RevRangeIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    // `RevRangeIter` pops from the top, so push the ascending roots smallest-first —
    // the largest is expanded first, giving descending output.
    let mut stack = Vec::new();
    for (node, k) in self.prefix_seed::<K, _>(key, inclusive) {
      stack.push(RangeFrame::Node { node, key: k });
    }
    RevRangeIter {
      stack,
      lower: Bound::Unbounded,
      done: false,
    }
  }
}

impl<P, C, V> Node<P, C, V>
where
  C: Ord + Clone,
  V: Clone,
  P: SharedPointerKind,
{
  /// Inserts `value` at the components yielded by `key` in the subtree rooted at
  /// `node_ptr`, copying on write. Returns the previous value if the exact key was
  /// already set.
  ///
  /// `key` is consumed lazily (mirroring the read path): only the components
  /// actually STORED — the new leaf's or split-suffix label — are cloned, so no
  /// whole-key `Vec` is materialized.
  pub(crate) fn insert<'k, K, I>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
    value: V,
  ) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let node = SharedPointer::make_mut(node_ptr);

    if key.peek().is_none() {
      return node.value.replace(value);
    }

    let first = key.peek().expect("key has a next component").clone();
    let i = match node.child_index_cmp::<K>(first) {
      Err(insert_at) => {
        // No edge begins with `first`: the new leaf's label is the WHOLE remaining
        // key. Consuming the iterator yields the peeked `first` too. A short label
        // stays inline (no heap buffer); only a long one spills. `to_owned` is the
        // sole allocation of the key walk (for a `Path`, one `OsString` per component).
        let label: Label<C> = key.map(K::to_owned).collect();
        // The label is never empty here (`key` had a next component). The index
        // update is computed up front — the last user-panic-capable step — so
        // everything after it is move-only and an unwind leaves the trie untouched.
        let update = node.firsts_with_inserted(insert_at, label[0].clone());
        let edge = Edge {
          label,
          child: SharedPointer::new(Node::leaf(value)),
        };
        node.insert_child_edge(insert_at, edge, update);
        debug_assert!(node.firsts_shape_ok());
        return None;
      }
      Ok(i) => i,
    };

    let (shared, label_len) = {
      let label = node.children()[i].label.as_slice();
      (match_prefix::<K, _>(label, key), label.len())
    };

    if shared == label_len {
      // The whole edge label is consumed; descend into the child with the same
      // (now-advanced) key iterator.
      return Node::insert::<K, _>(&mut node.children_mut()[i].child, key, value);
    }

    // Split edge `i` at `shared`. Build the COMPLETE replacement `mid` subtree —
    // its label clones, the reused old child (an O(1) pointer clone), the new
    // leaf, and the sorted child order — while edge `i` is still installed. Every
    // fallible step (collecting `key_rest`, the `head`/`tail` clones, the leaf
    // allocation, the user `Ord` that orders the two children) therefore runs
    // before anything is detached, so an unwind leaves the trie and `len`
    // untouched. Only the final single move splices `mid` in, dropping the old
    // edge (whose child was already cloned, so no subtree is lost).
    let key_rest: Label<C> = key.map(K::to_owned).collect();
    let (head, tail) = node.children()[i].label.split_at(shared);
    let head: Label<C> = head.iter().cloned().collect();
    let tail: Label<C> = tail.iter().cloned().collect();
    let old_child_edge = Edge {
      label: tail,
      child: node.children()[i].child.clone(),
    };

    // The mid node has at most two children — under the threshold, so no index.
    let mid_node = if key_rest.is_empty() {
      // The new key ends exactly at the split point: value lives on `mid`.
      Node::with_children(Some(value), std::vec![old_child_edge])
    } else {
      // The new key diverges from the old child within this edge: two children in
      // sorted order. The ordering `Ord` is the last fallible step before splicing.
      let new_leaf = Edge {
        label: key_rest,
        child: SharedPointer::new(Node::leaf(value)),
      };
      if new_leaf.label[0] < old_child_edge.label[0] {
        Node::with_children(None, std::vec![new_leaf, old_child_edge])
      } else {
        Node::with_children(None, std::vec![old_child_edge, new_leaf])
      }
    };

    // `head` keeps the original label's first component (`shared >= 1`), so the
    // packed index (when this node has one) still matches after the splice.
    node.children_mut()[i] = Edge {
      label: head,
      child: SharedPointer::new(mid_node),
    };
    debug_assert!(node.firsts_shape_ok());
    None
  }

  /// Removes the value at the components yielded by `key` from the subtree rooted
  /// at `node_ptr`, copying on write and re-compressing. Returns the removed value
  /// if present. The caller adjusts `len` (by one) only when this returns `Some`.
  ///
  /// Single lazy descent (no separate existence pass): every miss — a missing edge,
  /// a mid-edge divergence, or a key ending on a valueless node — is decided on the
  /// shared node **before** any [`make_mut`](SharedPointer::make_mut), so an absent
  /// key clones nothing and never disturbs structural sharing. On the found path a
  /// unique node is edited in place; a shared node is rebuilt lazily bottom-up (the
  /// [functional persistent-remove pattern]) — recursing into a clone of the child
  /// pointer (an O(1) refcount bump, not a node copy) and copying this node only once
  /// a descendant has actually changed. `key` is consumed lazily (mirroring
  /// [`insert`](Node::insert) and the read path), so no whole-key `Vec` is
  /// materialized.
  ///
  /// Panic safety: on a shared node the rebuilt copies bubble up through owned local
  /// pointers, and the ONLY write into the live tree is the outermost frame's own
  /// `make_mut` on `node_ptr` (or, at the root, the caller reassigning `self.root`) —
  /// which is the last user-`Clone`-capable step, after which only pointer moves and
  /// the label-MOVING [`normalize_child`] run. So a panicking user `Clone` anywhere on
  /// the way up unwinds before the live tree is ever mutated, leaving the original
  /// tree and `len` untouched; the taken value is merely dropped, never returned. The
  /// caller decrements `len` only on the returned `Some` (which an unwind never
  /// produces), so `len` is corrected there rather than here.
  ///
  /// [functional persistent-remove pattern]: https://en.wikipedia.org/wiki/Persistent_data_structure
  pub(crate) fn remove<'k, K, I>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
  ) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    if key.peek().is_none() {
      // Key ends here: this node is the target. A valueless node is a miss — decided
      // on the shared node (read-only), so it clones nothing; only a real hit reaches
      // `make_mut`.
      node_ptr.value.as_ref()?;
      return SharedPointer::make_mut(node_ptr).value.take();
    }

    let first = key.peek().expect("key has a next component").clone();
    // Locate and match the edge on the SHARED node: a missing edge or a mid-edge
    // divergence is a miss that clones nothing.
    let i = node_ptr.child_index_cmp::<K>(first).ok()?;
    {
      let label = node_ptr.children()[i].label.as_slice();
      if match_prefix::<K, _>(label, key) != label.len() {
        return None;
      }
    }

    // The edge matches; descend into child `i`. A unique node is edited in place
    // (no clone, exactly like a non-persistent trie); a shared node defers its copy
    // until a descendant is known to have changed.
    if let Some(node) = SharedPointer::get_mut(node_ptr) {
      let removed = Node::remove::<K, _>(&mut node.children_mut()[i].child, key);
      if removed.is_some() {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      return removed;
    }

    // Shared: recurse into a clone of the child pointer (an O(1) refcount bump, not a
    // node copy). On a miss below, the clone is dropped and this node is never copied
    // — so an absent key preserves sharing no matter how deep the divergence is.
    let mut child = node_ptr.children()[i].child.clone();
    let removed = Node::remove::<K, _>(&mut child, key)?;
    // A descendant changed: copy this node now and splice the rebuilt child.
    let node = SharedPointer::make_mut(node_ptr);
    node.children_mut()[i].child = child;
    normalize_child(node, i);
    debug_assert!(node.firsts_shape_ok());
    Some(removed)
  }

  /// Deletes the value at the components yielded by `key` from the subtree rooted
  /// at `node_ptr` without returning or cloning the removed value, preserving any
  /// surviving strict descendants, copying on write, and re-compressing. Returns
  /// `true` iff a value was present and removed.
  ///
  /// Single lazy descent (mirroring [`remove`](Node::remove)): every miss is
  /// decided on shared nodes before any copy-on-write, so an absent key clones
  /// nothing and preserves structural sharing. Unlike `remove`, the discarded `V`
  /// is never cloned even when the matched node is shared (`refcount > 1`): pure
  /// leaves are unlinked directly from the parent edge, and shared nodes with
  /// surviving descendants are rebuilt with `value: None` via
  /// [`clone_with_value`](Node::clone_with_value).
  ///
  /// Panic safety matches [`remove`](Node::remove): all fallible work precedes any
  /// mutation of the live tree, and the caller decrements `len` only on a `true`
  /// return.
  pub(crate) fn delete_exact<'k, K, I>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
  ) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    if key.peek().is_none() {
      if node_ptr.value.is_none() {
        return false;
      }
      if let Some(node) = SharedPointer::get_mut(node_ptr) {
        node.value = None;
      } else {
        *node_ptr = SharedPointer::new(node_ptr.clone_with_value(None));
      }
      return true;
    }

    let first = key.peek().expect("key has a next component").clone();
    let Ok(i) = node_ptr.child_index_cmp::<K>(first) else {
      return false;
    };
    {
      let label = node_ptr.children()[i].label.as_slice();
      if match_prefix::<K, _>(label, key) != label.len() {
        return false;
      }
    }

    if key.peek().is_none() {
      let target = &node_ptr.children()[i].child;
      if target.value.is_none() {
        return false;
      }
      if target.children().is_empty() {
        let node = SharedPointer::make_mut(node_ptr);
        node.remove_child_edge(i);
        debug_assert!(node.firsts_shape_ok());
        return true;
      }
    }

    if let Some(node) = SharedPointer::get_mut(node_ptr) {
      let deleted = Node::delete_exact::<K, _>(&mut node.children_mut()[i].child, key);
      if deleted {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      return deleted;
    }

    let mut child = node_ptr.children()[i].child.clone();
    if !Node::delete_exact::<K, _>(&mut child, key) {
      return false;
    }
    let node = SharedPointer::make_mut(node_ptr);
    node.children_mut()[i].child = child;
    normalize_child(node, i);
    debug_assert!(node.firsts_shape_ok());
    true
  }

  /// Single-descent lazy upsert: inserts, updates in place, or removes the value at
  /// `key` by applying `f` to `Option<V>`. Returns an [`UpsertOutcome`] telling
  /// ancestors whether to copy-on-write / normalize and [`Root::upsert_with`] how
  /// to adjust `len` once all fallible copy-on-write work succeeds.
  ///
  /// When `f(None) -> None`, performs zero `make_mut` along the entire path. When
  /// the target node is uniquely owned (`rc == 1`), moves the old value into `f`
  /// without cloning so callers (e.g. copy-on-write buckets) preserve refcount 1;
  /// unwind guards restore canonical shape and decrement `len` if `f` panics after
  /// taking the value. When the target node is shared, builds the replacement node
  /// via [`clone_with_value`](Node::clone_with_value) so `V` is cloned only once
  /// (for `f`), never a second time for the discarded slot.
  fn upsert_with<'k, K, I, F>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
    f: F,
  ) -> UpsertOutcome
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    if key.peek().is_none() {
      if node_ptr.value.is_none() {
        let Some(value) = f(None) else {
          return UpsertOutcome::Unchanged;
        };
        SharedPointer::make_mut(node_ptr).value = Some(value);
        return UpsertOutcome::Inserted;
      }

      if let Some(node) = SharedPointer::get_mut(node_ptr) {
        let old = node.value.take().expect("checked value.is_some()");
        let guard = DecLenOnUnwind(len);
        let next = f(Some(old));
        core::mem::forget(guard);
        return match next {
          Some(new_val) => {
            node.value = Some(new_val);
            UpsertOutcome::Replaced
          }
          None => UpsertOutcome::Removed,
        };
      }

      let old = node_ptr
        .value
        .as_ref()
        .expect("checked value.is_some()")
        .clone();
      let next = f(Some(old));
      let outcome = if next.is_none() {
        UpsertOutcome::Removed
      } else {
        UpsertOutcome::Replaced
      };
      *node_ptr = SharedPointer::new(node_ptr.clone_with_value(next));
      return outcome;
    }

    let first = key.peek().expect("key has a next component").clone();
    let i = match node_ptr.child_index_cmp::<K>(first) {
      Err(insert_at) => {
        // Capture the remaining key as owned components before invoking `f(None)`,
        // then re-verify strict neighbor order afterward in case `Owned` carries
        // aliased interior mutability (e.g. `Rc<Cell<_>>`) that `f` mutated.
        // Copy-on-write (`make_mut`) stays deferred until `Some(value)` validates.
        let label: Label<C> = key.map(K::to_owned).collect();
        let Some(value) = f(None) else {
          return UpsertOutcome::Unchanged;
        };
        assert!(
          insert_at
            .checked_sub(1)
            .is_none_or(|prev| node_ptr.children()[prev].label[0] < label[0])
            && node_ptr
              .children()
              .get(insert_at)
              .is_none_or(|next| label[0] < next.label[0]),
          "key component ordering changed during upsert_with callback"
        );
        let update = node_ptr.firsts_with_inserted(insert_at, label[0].clone());
        let edge = Edge {
          label,
          child: SharedPointer::new(Node::leaf(value)),
        };
        let node = SharedPointer::make_mut(node_ptr);
        node.insert_child_edge(insert_at, edge, update);
        debug_assert!(node.firsts_shape_ok());
        return UpsertOutcome::Inserted;
      }
      Ok(i) => i,
    };

    let (shared, label_len) = {
      let label = node_ptr.children()[i].label.as_slice();
      (match_prefix::<K, _>(label, key), label.len())
    };

    if shared != label_len {
      // Capture the unmatched suffix before invoking `f(None)`, then validate
      // divergence via `cmp` afterward in case `Owned` carries aliased interior
      // mutability that `f` mutated to match `tail[0]`. Copy-on-write stays deferred.
      let key_rest: Label<C> = key.map(K::to_owned).collect();
      let Some(value) = f(None) else {
        return UpsertOutcome::Unchanged;
      };
      let (head, tail) = node_ptr.children()[i].label.split_at(shared);
      let ord = key_rest.first().map(|c| c.cmp(&tail[0]));
      assert_ne!(
        ord,
        Some(Ordering::Equal),
        "key component ordering changed during upsert_with callback"
      );
      let head: Label<C> = head.iter().cloned().collect();
      let tail: Label<C> = tail.iter().cloned().collect();
      let old_child_edge = Edge {
        label: tail,
        child: node_ptr.children()[i].child.clone(),
      };
      let mid_node = match ord {
        None => Node::with_children(Some(value), std::vec![old_child_edge]),
        Some(Ordering::Less) => {
          let new_leaf = Edge {
            label: key_rest,
            child: SharedPointer::new(Node::leaf(value)),
          };
          Node::with_children(None, std::vec![new_leaf, old_child_edge])
        }
        Some(Ordering::Greater | Ordering::Equal) => {
          let new_leaf = Edge {
            label: key_rest,
            child: SharedPointer::new(Node::leaf(value)),
          };
          Node::with_children(None, std::vec![old_child_edge, new_leaf])
        }
      };
      let node = SharedPointer::make_mut(node_ptr);
      node.children_mut()[i] = Edge {
        label: head,
        child: SharedPointer::new(mid_node),
      };
      debug_assert!(node.firsts_shape_ok());
      return UpsertOutcome::Inserted;
    }

    if let Some(node) = SharedPointer::get_mut(node_ptr) {
      let guard = NormalizeOnUnwind { node, index: i };
      let outcome =
        Node::upsert_with::<K, _, _>(&mut guard.node.children_mut()[i].child, key, len, f);
      if outcome != UpsertOutcome::Removed {
        core::mem::forget(guard);
      }
      return outcome;
    }

    let mut child = node_ptr.children()[i].child.clone();
    let outcome = Node::upsert_with::<K, _, _>(&mut child, key, len, f);
    if outcome == UpsertOutcome::Unchanged {
      return UpsertOutcome::Unchanged;
    }
    let node = SharedPointer::make_mut(node_ptr);
    node.children_mut()[i].child = child;
    if outcome == UpsertOutcome::Removed {
      normalize_child(node, i);
    }
    debug_assert!(node.firsts_shape_ok());
    outcome
  }

  /// Unlinks every strict descendant of `key` under `node_ptr`, copying on write
  /// and re-compressing. Returns the number of values removed and decrements
  /// `*len` by that amount.
  ///
  /// `len` is corrected atomically with the (infallible) unlink — counting the
  /// removed subtree and clearing/removing it happen together, after the fallible
  /// make-mut/traversal and before the (fallible) `normalize_child` on the way
  /// back up. So an unwind before the unlink leaves `len` untouched, and an
  /// unwind during re-compression leaves `len` already accurate with every
  /// surviving key resolvable. Callers still capture any values they need first
  /// (see [`crate::unsync::Radix::drain_descendants`]).
  pub(crate) fn unlink_descendants<'k, K, I>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let node = SharedPointer::make_mut(node_ptr);

    if key.peek().is_none() {
      // `key` ends here: every child subtree is a strict descendant — drop them.
      // Counting and clearing are infallible, so `len` is corrected atomically
      // with the unlink (after the fallible make-mut above).
      let removed: usize = node.children().iter().map(|edge| edge.child.count()).sum();
      *len -= removed;
      node.children.clear();
      node.firsts = Vec::new();
      return removed;
    }

    let first = key.peek().expect("key has a next component").clone();
    let Ok(i) = node.child_index_cmp::<K>(first) else {
      return 0;
    };
    let (shared, label_len) = {
      let label = node.children()[i].label.as_slice();
      (match_prefix::<K, _>(label, key), label.len())
    };

    if shared == label_len {
      // Whole label consumed: recurse (which unlinks and corrects `len` deeper),
      // then re-canonicalize this node — the (fallible) normalize runs only after
      // the deeper unlink already adjusted `len`.
      let removed = Node::unlink_descendants::<K, _>(&mut node.children_mut()[i].child, key, len);
      if removed > 0 {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      removed
    } else if key.peek().is_none() {
      // `key` ends mid-edge: the whole child subtree is strict descendants.
      // Count and remove are infallible, so `len` is corrected with the unlink.
      let removed = node.children()[i].child.count();
      *len -= removed;
      node.remove_child_edge(i);
      debug_assert!(node.firsts_shape_ok());
      removed
    } else {
      // `key` diverges from this edge — nothing matches, no change.
      0
    }
  }

  /// Unlinks the value at `key` *and* every strict descendant (the whole subtree
  /// rooted at `key`), copying on write and re-compressing. Returns the number of
  /// values removed and decrements `*len` by that amount.
  ///
  /// This is the node-inclusive counterpart to [`unlink_descendants`]: it also
  /// drops the value stored exactly at `key`, and like it, drops the doomed subtree
  /// by unlinking its edge from the (copied) parent — never `make_mut`-ing the
  /// subtree, so no *removed* value is cloned. `key` must be non-empty (the
  /// empty-prefix whole-trie case is handled by [`Root`] dropping its root). The
  /// same panic-safety contract holds — `len` is corrected atomically with the
  /// (infallible) unlink, after the fallible make-mut/traversal and before the
  /// (fallible, but label-MOVING and therefore user-panic-free) `normalize_child`
  /// on the way up.
  ///
  /// [`unlink_descendants`]: Node::unlink_descendants
  pub(crate) fn unlink_prefix<'k, K, I>(
    node_ptr: &mut SharedPointer<Node<P, C, V>, P>,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    // PRECONDITION: `key` is non-empty. The whole-trie (empty-prefix) case is
    // handled by the `Root` wrapper dropping its root pointer, so we never
    // `make_mut` a node we are about to clear — which would clone the very values
    // being deleted. Here `make_mut` only copies ANCESTORS on the path to `key`
    // (ordinary copy-on-write, shared by every mutator); the doomed subtree itself
    // is dropped by unlinking its edge, never cloned.
    let node = SharedPointer::make_mut(node_ptr);
    let first = key
      .peek()
      .expect("unlink_prefix requires a non-empty key")
      .clone();

    let Ok(i) = node.child_index_cmp::<K>(first) else {
      return 0;
    };
    let (shared, label_len) = {
      let label = node.children()[i].label.as_slice();
      (match_prefix::<K, _>(label, key), label.len())
    };

    if key.peek().is_none() {
      // `key` ends at or within this edge: the whole child subtree is at or below
      // `key`. Unlink the edge from this already-copied parent — that drops the
      // value at `key` and every descendant via the pointer, with NO `make_mut` on
      // the doomed subtree, so none of the removed values is cloned. `count` is
      // inclusive (node + descendants), so `len` is corrected atomically with the
      // (infallible) removal. Checked before the descend case so a `key` ending
      // exactly at the child node boundary unlinks here rather than recursing into
      // (and copying) the target.
      let removed = node.children()[i].child.count();
      *len -= removed;
      node.remove_child_edge(i);
      debug_assert!(node.firsts_shape_ok());
      removed
    } else if shared == label_len {
      // Whole label consumed and `key` continues: recurse, then re-canonicalize
      // this node (which may now have a pruned-empty or single-child child).
      let removed = Node::unlink_prefix::<K, _>(&mut node.children_mut()[i].child, key, len);
      if removed > 0 {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      removed
    } else {
      // `key` diverges from this edge — nothing matches, no change.
      0
    }
  }
}

/// The persistent-radix state shared by both public faces: a lazily-allocated
/// root plus an incrementally-tracked value count.
///
/// All trie operations live here, generic over `P`; [`crate::unsync::Radix`] and
/// [`crate::sync::Radix`] are thin wrappers that fix `P` and forward, so the COW
/// algorithm exists in exactly one place.
pub(crate) struct Root<P, C, V>
where
  P: SharedPointerKind,
{
  // `None` is the empty trie; the root node is allocated lazily on first insert
  // so that `new` is `const` (a refcounted allocation is not a `const` op).
  root: Option<SharedPointer<Node<P, C, V>, P>>,
  len: usize,
}

// O(1) clone — no `V: Clone` (the pointer is bumped, values are not touched).
impl<P, C, V> Clone for Root<P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      root: self.root.clone(),
      len: self.len,
    }
  }
}

impl<P, C, V> Root<P, C, V>
where
  P: SharedPointerKind,
{
  /// Creates an empty trie. `const`: no allocation until the first insert.
  #[inline]
  pub(crate) const fn new() -> Self {
    Self { root: None, len: 0 }
  }

  /// Returns the number of values stored in the trie.
  #[inline]
  pub(crate) const fn len(&self) -> usize {
    self.len
  }

  /// Returns `true` if the trie holds no values.
  #[inline]
  pub(crate) const fn is_empty(&self) -> bool {
    self.len == 0
  }

  /// Removes every value, resetting the trie to empty.
  #[inline]
  pub(crate) fn clear(&mut self) {
    self.root = None;
    self.len = 0;
  }
}

impl<P, C, V> Root<P, C, V>
where
  C: Ord,
  P: SharedPointerKind,
{
  /// Returns a reference to the value stored at exactly `key`, if any.
  #[inline]
  pub(crate) fn get<'k, K, I>(&self, key: I) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    self.root.as_ref()?.get::<K, _>(key)
  }

  /// Returns the value of the deepest stored prefix of `key`; `inclusive` decides
  /// whether an exact match is its own ancestor.
  #[inline]
  pub(crate) fn ancestor<'k, K, I>(&self, key: I, inclusive: bool) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    self.root.as_ref()?.ancestor::<K, _>(key, inclusive)
  }

  /// Iterates references to every value in the trie, in key order.
  #[inline]
  pub(crate) fn values(&self) -> ValueIter<'_, P, C, V> {
    match self.root.as_ref() {
      Some(root) => root.value_iter(),
      None => ValueIter::empty(),
    }
  }

  /// Iterates references to the values of `key`'s ancestors (inclusive).
  #[inline]
  pub(crate) fn ancestors<'a, 'k, K, I>(&'a self, key: I) -> SliceIter<'a, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => SliceIter::new(root.ancestors::<K, _>(key)),
      None => SliceIter::new(Vec::new()),
    }
  }

  /// Iterates references to the values of `key`'s strict descendants.
  #[inline]
  pub(crate) fn descendants<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_iter::<K, _>(key),
      None => ValueIter::empty(),
    }
  }

  /// Returns the smallest key (component lexicographic order) and its value.
  #[inline]
  pub(crate) fn minimum(&self) -> Option<(Vec<C>, &V)>
  where
    C: Clone,
  {
    self.root.as_ref()?.minimum()
  }

  /// Returns the largest key (component lexicographic order) and its value.
  #[inline]
  pub(crate) fn maximum(&self) -> Option<(Vec<C>, &V)>
  where
    C: Clone,
  {
    self.root.as_ref()?.maximum()
  }

  /// Iterates references to every value in the trie, in reverse key order.
  #[inline]
  pub(crate) fn values_rev(&self) -> RevValueIter<'_, P, C, V> {
    match self.root.as_ref() {
      Some(root) => root.rev_value_iter(),
      None => RevValueIter::empty(),
    }
  }

  /// Iterates references to the values of `key`'s strict descendants, in reverse
  /// key order.
  #[inline]
  pub(crate) fn descendants_rev<'k, K, I>(&self, key: I) -> RevValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_rev_iter::<K, _>(key),
      None => RevValueIter::empty(),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within
  /// `[lower, upper]`, in ascending key order.
  #[inline]
  pub(crate) fn range(&self, lower: Bound<Vec<C>>, upper: Bound<Vec<C>>) -> RangeIter<'_, P, C, V>
  where
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.range_iter(lower, upper),
      None => RangeIter::empty(),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `[lower, upper]`,
  /// in **descending** key order (the mirror of [`range`](Self::range)).
  #[inline]
  pub(crate) fn rev_range(
    &self,
    lower: Bound<Vec<C>>,
    upper: Bound<Vec<C>>,
  ) -> RevRangeIter<'_, P, C, V>
  where
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.rev_range_iter(lower, upper),
      None => RevRangeIter::empty(),
    }
  }

  /// Iterates references to the values of every descendant of `key` **including the
  /// value at `key` itself** (the node-inclusive mirror of
  /// [`descendants`](Self::descendants)).
  #[inline]
  pub(crate) fn descendants_inclusive<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_iter_inclusive::<K, _>(key),
      None => ValueIter::empty(),
    }
  }

  /// Forward `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), ascending.
  #[inline]
  pub(crate) fn prefix_entries<'k, K, I>(&self, key: I, inclusive: bool) -> RangeIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.prefix_range_iter::<K, _>(key, inclusive),
      None => RangeIter::empty(),
    }
  }

  /// Reverse `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), descending.
  #[inline]
  pub(crate) fn prefix_entries_rev<'k, K, I>(
    &self,
    key: I,
    inclusive: bool,
  ) -> RevRangeIter<'_, P, C, V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.prefix_rev_range_iter::<K, _>(key, inclusive),
      None => RevRangeIter::empty(),
    }
  }

  /// Collects `(key, value)` for every stored key that is a prefix of `key`
  /// (inclusive), in root-to-`key` order.
  #[inline]
  pub(crate) fn ancestor_entries<'k, K, I>(&self, key: I) -> Vec<(Vec<C>, &V)>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.ancestor_entries::<K, _>(key),
      None => Vec::new(),
    }
  }
}

impl<P, C, V> Root<P, C, V>
where
  C: Ord + Clone,
  V: Clone,
  P: SharedPointerKind,
{
  /// Inserts `value` at the components yielded by `key`, returning the previous
  /// value if the key was set. `key` is consumed lazily; only stored components are
  /// cloned (no whole-key `Vec`).
  pub(crate) fn insert<'k, K, I>(&mut self, key: I, value: V) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut key = key.peekable();
    let root = self
      .root
      .get_or_insert_with(|| SharedPointer::new(Node::new()));
    let old = Node::insert::<K, _>(root, &mut key, value);
    if old.is_none() {
      self.len += 1;
    }
    old
  }

  /// Removes and returns the value at exactly the components yielded by `key`, if
  /// any. `key` is walked lazily in a single descent (no whole-key `Vec`).
  ///
  /// [`Node::remove`] avoids copy-on-write on an absent key entirely (the miss is
  /// decided on shared nodes), so a single pass suffices — no separate read-only
  /// existence pass. `len` is decremented here, only on a real removal, after the
  /// (fallible) descent has returned: a panicking user `Clone` unwinds without
  /// producing `Some`, leaving the trie and `len` consistent.
  pub(crate) fn remove<'k, K, I>(&mut self, key: I) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let root = self.root.as_mut()?;
    let removed = Node::remove::<K, _>(root, &mut key.peekable());
    if removed.is_some() {
      self.len -= 1;
    }
    removed
  }

  /// Deletes the value at exactly the components yielded by `key`, preserving any
  /// surviving strict descendants, and returns `true` iff a value was removed.
  ///
  /// Like [`remove`](Root::remove), this is a single lazy descent that avoids
  /// copy-on-write on a miss. Unlike `remove`, it never clones the discarded value
  /// even when the matched node is shared between snapshots.
  pub(crate) fn delete_exact<'k, K, I>(&mut self, key: I) -> bool
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let Some(root) = self.root.as_mut() else {
      return false;
    };
    let mut key = key.peekable();
    if key.peek().is_none() && root.value.is_some() && root.children().is_empty() {
      self.root = None;
      self.len = 0;
      return true;
    }
    let deleted = Node::delete_exact::<K, _>(root, &mut key);
    if deleted {
      self.len -= 1;
    }
    deleted
  }

  /// Inserts, updates in place, or removes the entry at `key` in a single lazy
  /// descent by applying `f` to `Option<V>`.
  pub(crate) fn upsert_with<'k, K, I, F>(&mut self, key: I, f: F)
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    F: FnOnce(Option<V>) -> Option<V>,
  {
    let Some(root) = self.root.as_mut() else {
      // Capture the key before `f(None)` for snapshot consistency with non-empty
      // tries while keeping root allocation deferred until `Some(value)`.
      let label: Label<C> = key.map(K::to_owned).collect();
      if let Some(value) = f(None) {
        let root = if label.is_empty() {
          Node::leaf(value)
        } else {
          Node::with_children(
            None,
            std::vec![Edge {
              label,
              child: SharedPointer::new(Node::leaf(value)),
            }],
          )
        };
        self.root = Some(SharedPointer::new(root));
        self.len = 1;
      }
      return;
    };
    let mut key = key.peekable();
    match Node::upsert_with::<K, _, _>(root, &mut key, &mut self.len, f) {
      UpsertOutcome::Inserted => self.len += 1,
      UpsertOutcome::Removed => self.len -= 1,
      UpsertOutcome::Unchanged | UpsertOutcome::Replaced => {}
    }
  }

  /// Removes every *strict* descendant of the components yielded by `make_key`
  /// (the value at the key, if any, is kept), returning the number of values
  /// removed. Never clones a `V`. Two-pass over `make_key` (existence, then
  /// unlink); see [`Root::remove`] for the contract.
  pub(crate) fn remove_descendants<'k, K, F, I>(&mut self, make_key: F) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    // Read-only existence check: nothing to remove means no copy-on-write (so
    // structural sharing is preserved) and no `len` change. This traversal is
    // fallible (user comparisons) but mutates nothing, so a panic is harmless.
    if self.descendants::<K, _>(make_key()).next().is_none() {
      return 0;
    }
    // `unlink_descendants` counts and unlinks the strict descendants, correcting
    // `len` atomically with the (infallible) unlink — and never cloning a `V`.
    match self.root.as_mut() {
      Some(root) => {
        Node::unlink_descendants::<K, _>(root, &mut make_key().peekable(), &mut self.len)
      }
      None => 0,
    }
  }

  /// Removes every *strict* descendant of the components yielded by `make_key` and
  /// returns their values (the value at the key, if any, is kept). Clones values
  /// out before unlinking. Two-pass over `make_key` (capture, then unlink); see
  /// [`Root::remove`] for the contract.
  pub(crate) fn drain_descendants<'k, K, F, I>(&mut self, make_key: F) -> Vec<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    // Phase 1 (read-only, fallible): clone every strict-descendant value out
    // FIRST, before unlinking anything. A `V::clone` panic here unwinds with the
    // trie and `len` completely untouched. This also doubles as the
    // nothing-to-drain check: an empty result means no copy-on-write (preserving
    // structural sharing).
    let out: Vec<V> = self.descendants::<K, _>(make_key()).cloned().collect();
    if out.is_empty() {
      return out;
    }
    // Phase 2: the values are safely captured, so commit the structural change.
    // `unlink_descendants` corrects `len` atomically with the (infallible) unlink.
    if let Some(root) = self.root.as_mut() {
      Node::unlink_descendants::<K, _>(root, &mut make_key().peekable(), &mut self.len);
    }
    out
  }

  /// Removes the value at the components yielded by `make_key` *and* every strict
  /// descendant (node-inclusive), returning the number of values removed. Clones no
  /// *removed* value — only the copy-on-write path to the key is duplicated, exactly
  /// like every other mutator. Two-pass over `make_key` (existence, then unlink);
  /// see [`Root::remove`] for the contract.
  pub(crate) fn delete_prefix<'k, K, F, I>(&mut self, make_key: F) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    if make_key().next().is_none() {
      // Whole-trie delete: drop the root pointer outright. No `make_mut`, so not
      // even the root's own path is copied and no value is cloned.
      let removed = self.len;
      self.root = None;
      self.len = 0;
      return removed;
    }
    // Read-only existence check: if nothing is stored at or below `key`, there is
    // nothing to remove, so skip the copy-on-write entirely (preserving structural
    // sharing) and leave `len` alone. The traversal is fallible (user comparisons)
    // but mutates nothing, so a panic here is harmless.
    let nothing_here = self.get::<K, _>(make_key()).is_none()
      && self.descendants::<K, _>(make_key()).next().is_none();
    if nothing_here {
      return 0;
    }
    // `unlink_prefix` counts and unlinks the whole subtree at `key`, correcting
    // `len` atomically with the (infallible) unlink — unlinking the edge rather than
    // copying the doomed subtree, so no removed value is cloned.
    match self.root.as_mut() {
      Some(root) => Node::unlink_prefix::<K, _>(root, &mut make_key().peekable(), &mut self.len),
      None => 0,
    }
  }

  /// Removes the value at the components yielded by `make_key` *and* every strict
  /// descendant (node-inclusive) and returns their values in ascending key order
  /// (the value at the key itself, if any, first). Clones values out before
  /// unlinking. Two-pass over `make_key` (capture, then unlink); see
  /// [`Root::remove`] for the contract.
  pub(crate) fn drain_prefix<'k, K, F, I>(&mut self, make_key: F) -> Vec<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    if make_key().next().is_none() {
      // Whole-trie drain: capture every value (the key is empty, so no key walk is
      // needed), then drop the root pointer outright — no `make_mut`, no re-clone.
      let out: Vec<V> = self.values().cloned().collect();
      self.root = None;
      self.len = 0;
      return out;
    }
    // Phase 1 (read-only, fallible): clone the value at `key` (which sorts before
    // all descendants) then every strict-descendant value, in ascending key order,
    // BEFORE unlinking anything. A `V::clone` panic here unwinds with the trie and
    // `len` completely untouched. The emptiness check also doubles as the
    // nothing-to-drain guard: an empty result means no copy-on-write.
    let mut out: Vec<V> = Vec::new();
    if let Some(v) = self.get::<K, _>(make_key()) {
      out.push(v.clone());
    }
    out.extend(self.descendants::<K, _>(make_key()).cloned());
    if out.is_empty() {
      return out;
    }
    // Phase 2: the values are safely captured, so commit the structural change.
    // `unlink_prefix` unlinks the doomed edge rather than copying the subtree, so it
    // never re-clones the values phase 1 already captured.
    if let Some(root) = self.root.as_mut() {
      Node::unlink_prefix::<K, _>(root, &mut make_key().peekable(), &mut self.len);
    }
    out
  }
}

#[cfg(test)]
impl<P, C, V> Root<P, C, V>
where
  C: Ord,
  P: SharedPointerKind,
{
  /// Test-only: number of direct edges from the root.
  pub(crate) fn root_child_count(&self) -> usize {
    self.root.as_ref().map_or(0, |r| r.children().len())
  }

  /// Test-only: whether the root holds a value.
  pub(crate) fn root_has_value(&self) -> bool {
    self.root.as_ref().is_some_and(|r| r.value.is_some())
  }

  /// Test-only: the true value count by walking the trie, to cross-check the
  /// incrementally-tracked `len`.
  pub(crate) fn count_values(&self) -> usize {
    self.root.as_ref().map_or(0, |r| r.count())
  }

  /// Test-only: whether the trie is in canonical path-compressed form.
  pub(crate) fn is_canonical(&self) -> bool {
    self.root.as_ref().is_none_or(|r| r.is_canonical(true))
  }

  /// Test-only: the child subtree pointer for the root edge starting with
  /// component `first`, for structural-sharing (`ptr_eq`) assertions.
  pub(crate) fn edge_child(&self, first: &C) -> Option<SharedPointer<Node<P, C, V>, P>> {
    let root = self.root.as_ref()?;
    let i = root.child_index(first).ok()?;
    Some(root.children()[i].child.clone())
  }
}

/// Depth-first iterator over references to every value in a forest of subtrees,
/// in key order. Shared by the public `values` / `descendants` iterators.
pub(crate) struct ValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  stack: Vec<&'a Node<P, C, V>>,
}

impl<'a, P, C, V> ValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  pub(crate) const fn empty() -> Self {
    Self { stack: Vec::new() }
  }

  #[inline]
  pub(crate) const fn from_stack(stack: Vec<&'a Node<P, C, V>>) -> Self {
    Self { stack }
  }
}

impl<'a, P, C, V> Iterator for ValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  type Item = &'a V;

  fn next(&mut self) -> Option<Self::Item> {
    while let Some(node) = self.stack.pop() {
      // push children in reverse so the smallest is visited first (key order)
      for edge in node.children().iter().rev() {
        self.stack.push(&edge.child);
      }
      if let Some(v) = node.value.as_ref() {
        return Some(v);
      }
    }
    None
  }
}

/// Iterator over a pre-collected list of value references (the ancestor chain).
pub(crate) struct SliceIter<'a, V> {
  values: Vec<&'a V>,
  pos: usize,
}

impl<'a, V> SliceIter<'a, V> {
  #[inline]
  pub(crate) const fn new(values: Vec<&'a V>) -> Self {
    Self { values, pos: 0 }
  }
}

impl<'a, V> Iterator for SliceIter<'a, V> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    let v = self.values.get(self.pos).copied();
    if v.is_some() {
      self.pos += 1;
    }
    v
  }
}

/// After a child edge has been mutated, restore canonical (path-compressed)
/// shape at index `i` of `node`: prune an emptied child, or collapse a
/// valueless single-child child by extending the edge label.
fn normalize_child<P, C, V>(node: &mut Node<P, C, V>, i: usize)
where
  C: Clone,
  V: Clone,
  P: SharedPointerKind,
{
  if node.children()[i].child.value.is_some() {
    return;
  }
  match node.children()[i].child.children().len() {
    0 => {
      // Dead end: drop the edge entirely.
      node.remove_child_edge(i);
    }
    1 => {
      // Redundant node: splice its single grandchild edge into this edge by
      // MOVING both labels. The child was un-shared on the way down, so we own it
      // here — cloning the labels would be wasteful and, worse, a panic hazard for
      // any value still in flight up the call stack (a `remove`/`drain` return).
      //
      // This runs post-commit (the value is already taken/unlinked), so it must
      // not unwind on user code: it performs NO `C`/`V` clone and no `Ord`.
      // The lone allocation (the merged label) can only fail with OOM, which aborts
      // rather than unwinds (see the crate panic-safety docs), so the in-flight
      // return value is never dropped by an unwind here.
      let merged_len =
        node.children()[i].label.len() + node.children()[i].child.children()[0].label.len();
      let mut merged: Label<C> = SmallVec::with_capacity(merged_len);
      let grandchild_edge = {
        let child = SharedPointer::make_mut(&mut node.children_mut()[i].child);
        // A single-child node is under the threshold, so it carries no packed
        // index to maintain here; it is dropped right after popping.
        child.children.pop().expect("checked exactly one child")
      };
      merged.extend(core::mem::take(&mut node.children_mut()[i].label));
      merged.extend(grandchild_edge.label);
      // The merged label starts with the old label's components, so the packed
      // index (when this node has one) still matches.
      let edge = &mut node.children_mut()[i];
      edge.label = merged;
      edge.child = grandchild_edge.child;
    }
    _ => {}
  }
}

/// Length of the longest common prefix between a stored `label` and the walked
/// components remaining in `key`, comparing each stored component against the walked
/// one via [`K::compare`](RadixKey::compare) (`K::Owned == C`). Consumes the matched
/// components from `key`. The walked component is `Clone` (per [`RadixKey::Component`]),
/// so it can be cloned out of the peek for the comparison without disturbing `key`.
pub(crate) fn match_prefix<'k, K, I>(label: &[K::Owned], key: &mut core::iter::Peekable<I>) -> usize
where
  K: RadixKey + ?Sized + 'k,
  I: Iterator<Item = K::Component<'k>>,
{
  let mut shared = 0;
  for c in label {
    match key.peek() {
      Some(item) if K::compare(c, item.clone()) == Ordering::Equal => {
        shared += 1;
        key.next();
      }
      _ => break,
    }
  }
  shared
}

/// Length of the longest common prefix of two component slices.
pub(crate) fn common_len<C>(a: &[C], b: &[C]) -> usize
where
  C: PartialEq,
{
  a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// Appends a clone of each of `labels` to `dst`.
fn extend_key<C>(dst: &mut Vec<C>, labels: &[C])
where
  C: Clone,
{
  dst.extend(labels.iter().cloned());
}

/// Clones a component slice into a fresh key vector.
fn dup_key<C>(key: &[C]) -> Vec<C>
where
  C: Clone,
{
  key.to_vec()
}

/// A frame in [`RevValueIter`]'s explicit DFS stack: either a subtree still to be
/// expanded, or a value ready to be yielded once its descendants are exhausted.
enum RevFrame<'a, P, C, V>
where
  P: SharedPointerKind,
{
  Node(&'a Node<P, C, V>),
  Value(&'a V),
}

/// Depth-first iterator over references to every value in a forest of subtrees, in
/// *reverse* key order (mirror of [`ValueIter`]). A node's own value sorts before
/// all its descendants, so descending order visits the larger children first and
/// the node's own value last.
pub(crate) struct RevValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  stack: Vec<RevFrame<'a, P, C, V>>,
}

impl<'a, P, C, V> RevValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  pub(crate) const fn empty() -> Self {
    Self { stack: Vec::new() }
  }

  /// Seeds the stack from a forest of subtree roots given in *ascending* key
  /// order; iteration then yields them in descending order (the last/largest root
  /// is processed first).
  #[inline]
  fn from_nodes(nodes: Vec<&'a Node<P, C, V>>) -> Self {
    Self {
      stack: nodes.into_iter().map(RevFrame::Node).collect(),
    }
  }
}

impl<'a, P, C, V> Iterator for RevValueIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  type Item = &'a V;

  fn next(&mut self) -> Option<Self::Item> {
    while let Some(frame) = self.stack.pop() {
      match frame {
        RevFrame::Node(node) => {
          // Push the value first (deepest), so it is yielded only after every
          // child; push children in ascending order so the largest lands on top
          // and is visited first (descending key order).
          if let Some(v) = node.value.as_ref() {
            self.stack.push(RevFrame::Value(v));
          }
          for edge in node.children() {
            self.stack.push(RevFrame::Node(&edge.child));
          }
        }
        RevFrame::Value(v) => return Some(v),
      }
    }
    None
  }
}

/// A frame in [`RangeIter`]'s explicit DFS stack. Each frame carries the
/// reconstructed key prefix from the root, so a yielded entry's full key is built
/// without a second traversal.
enum RangeFrame<'a, P, C, V>
where
  P: SharedPointerKind,
{
  Node {
    node: &'a Node<P, C, V>,
    key: Vec<C>,
  },
  Yield {
    key: Vec<C>,
    value: &'a V,
  },
}

/// Forward cursor over `(key, value)` entries within a range, in ascending key
/// order. Borrows the shared node graph (`&V`, no value clones); each yielded key
/// is reconstructed by concatenating the root-to-node edge labels.
pub(crate) struct RangeIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  stack: Vec<RangeFrame<'a, P, C, V>>,
  upper: Bound<Vec<C>>,
  done: bool,
}

impl<P, C, V> RangeIter<'_, P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  pub(crate) const fn empty() -> Self {
    Self {
      stack: Vec::new(),
      upper: Bound::Unbounded,
      done: true,
    }
  }
}

impl<'a, P, C, V> Iterator for RangeIter<'a, P, C, V>
where
  C: Ord + Clone,
  P: SharedPointerKind,
{
  type Item = (Vec<C>, &'a V);

  fn next(&mut self) -> Option<Self::Item> {
    if self.done {
      return None;
    }
    while let Some(frame) = self.stack.pop() {
      match frame {
        RangeFrame::Node { node, key } => {
          // Push children in reverse so the smallest is visited first (ascending),
          // then the node's own value on top so it precedes its descendants.
          for edge in node.children().iter().rev() {
            let mut child_key = dup_key::<C>(&key);
            extend_key::<C>(&mut child_key, &edge.label);
            self.stack.push(RangeFrame::Node {
              node: &edge.child,
              key: child_key,
            });
          }
          if let Some(value) = node.value.as_ref() {
            self.stack.push(RangeFrame::Yield { key, value });
          }
        }
        RangeFrame::Yield { key, value } => {
          // Entries arrive in ascending order, so the first key past the upper
          // bound ends iteration: nothing remaining can be within range.
          let within = match &self.upper {
            Bound::Unbounded => true,
            Bound::Included(ub) => key.cmp(ub) != Ordering::Greater,
            Bound::Excluded(ub) => key.cmp(ub) == Ordering::Less,
          };
          if within {
            return Some((key, value));
          }
          self.done = true;
          self.stack.clear();
          return None;
        }
      }
    }
    self.done = true;
    None
  }
}

/// Seeds `stack` (for ascending iteration) with exactly the entries of `node`'s
/// subtree whose full key is `>= lower` (`included`) or `> lower` (otherwise),
/// where `lower == key ++ suffix`. `key` is the already-reconstructed prefix from
/// the root to `node`.
///
/// The frames are pushed so the normal ascending expansion yields them in order:
/// the matching child's seeded frames sit above (are popped before) the wholly
/// greater right siblings.
fn seed_lower<'a, P, C, V>(
  stack: &mut Vec<RangeFrame<'a, P, C, V>>,
  node: &'a Node<P, C, V>,
  key: Vec<C>,
  suffix: &[C],
  included: bool,
) where
  C: Ord + Clone,
  P: SharedPointerKind,
{
  let Some(first) = suffix.first() else {
    // `lower` is exactly this node's key. Its descendants all outrank it, so they
    // are included wholesale; the node's own value is included only when the bound
    // is inclusive.
    if included {
      stack.push(RangeFrame::Node { node, key });
    } else {
      for edge in node.children().iter().rev() {
        let mut child_key = dup_key::<C>(&key);
        extend_key::<C>(&mut child_key, &edge.label);
        stack.push(RangeFrame::Node {
          node: &edge.child,
          key: child_key,
        });
      }
    }
    return;
  };

  // `lower` extends strictly below this node, so the node's own value (a proper
  // prefix of `lower`) is below the bound and excluded. Children fall into three
  // groups by their first component relative to `first`. `first` is a stored owned
  // component (from the materialized bound), so this is a stored-vs-stored search.
  let idx = node.child_index(first);
  let gt_start = match idx {
    Ok(i) => i + 1,
    Err(i) => i,
  };
  // Children whose first component exceeds `first` are wholly above the bound, and
  // sort after the matching child's subtree — push them first (deepest), reversed
  // so the smallest of them is popped first.
  for edge in node.children()[gt_start..].iter().rev() {
    let mut child_key = dup_key::<C>(&key);
    extend_key::<C>(&mut child_key, &edge.label);
    stack.push(RangeFrame::Node {
      node: &edge.child,
      key: child_key,
    });
  }
  // Children whose first component is below `first` are wholly below the bound and
  // excluded. The matching child (if any) is seeded last, so its frames sit on top.
  if let Ok(i) = idx {
    let edge = &node.children()[i];
    let shared = common_len::<C>(&edge.label, suffix);
    let mut child_key = dup_key::<C>(&key);
    extend_key::<C>(&mut child_key, &edge.label);
    if shared == edge.label.len() {
      // Whole edge matched: continue the descent with the remaining suffix.
      seed_lower(stack, &edge.child, child_key, &suffix[shared..], included);
    } else if shared == suffix.len() {
      // `lower` runs out mid-edge: it is a proper prefix of every key in this
      // subtree, so all of them strictly exceed it — include the whole subtree.
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key: child_key,
      });
    } else if suffix[shared] < edge.label[shared] {
      // The edge diverges above `lower`: the whole subtree exceeds it — include it.
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key: child_key,
      });
    }
    // Otherwise the edge diverges below `lower`: the whole subtree is excluded.
  }
}

/// Seeds `stack` (for DESCENDING iteration) with exactly the entries of `node`'s
/// subtree whose full key is `<= upper` (`included`) or `< upper` (otherwise),
/// where `upper == key ++ suffix`. The mirror of [`seed_lower`]: frames are pushed
/// so the descending expansion yields them in order — the matching child's seeded
/// frames sit above (are popped before) the wholly-smaller left siblings, which sit
/// above the node's own value.
fn seed_upper<'a, P, C, V>(
  stack: &mut Vec<RangeFrame<'a, P, C, V>>,
  node: &'a Node<P, C, V>,
  key: Vec<C>,
  suffix: &[C],
  included: bool,
) where
  C: Ord + Clone,
  P: SharedPointerKind,
{
  let Some(first) = suffix.first() else {
    // `upper` is exactly this node's key. Its descendants all outrank it (exceed
    // `upper`) and are excluded; the node's own value is included only when the
    // bound is inclusive.
    if included && let Some(value) = node.value.as_ref() {
      stack.push(RangeFrame::Yield { key, value });
    }
    return;
  };

  // `upper` extends strictly below this node, so the node's own value (a proper
  // prefix of `upper`) is below the bound and INCLUDED. It is the smallest key in
  // this local group, so push it first (deepest, yielded last).
  if let Some(value) = node.value.as_ref() {
    stack.push(RangeFrame::Yield {
      key: dup_key::<C>(&key),
      value,
    });
  }
  let idx = node.child_index(first);
  let lt_end = match idx {
    Ok(i) => i,
    Err(i) => i,
  };
  // Children whose first component is below `first` are wholly below the bound and
  // sort before the matching child's subtree; push them next (ascending, so the
  // largest lands higher and is popped first).
  for edge in node.children()[..lt_end].iter() {
    let mut child_key = dup_key::<C>(&key);
    extend_key::<C>(&mut child_key, &edge.label);
    stack.push(RangeFrame::Node {
      node: &edge.child,
      key: child_key,
    });
  }
  // The matching child (if any) holds the keys nearest `upper`; seed it last so its
  // frames sit on top and are popped first. Children whose first component exceeds
  // `first` are wholly above the bound and excluded.
  if let Ok(i) = idx {
    let edge = &node.children()[i];
    let shared = common_len::<C>(&edge.label, suffix);
    let mut child_key = dup_key::<C>(&key);
    extend_key::<C>(&mut child_key, &edge.label);
    if shared == edge.label.len() {
      // Whole edge matched: continue the descent with the remaining suffix.
      seed_upper(stack, &edge.child, child_key, &suffix[shared..], included);
    } else if shared == suffix.len() {
      // `upper` runs out mid-edge: it is a proper prefix of every key in this
      // subtree, so all of them strictly exceed it — exclude the whole subtree.
    } else if suffix[shared] > edge.label[shared] {
      // The edge diverges below `upper`: the whole subtree is below it — include it.
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key: child_key,
      });
    }
    // Otherwise the edge diverges above `upper`: the whole subtree is excluded.
  }
}

/// Reverse cursor over `(key, value)` entries within a range, in DESCENDING key
/// order (the mirror of [`RangeIter`]). Borrows the shared node graph (`&V`, no
/// value clones); each yielded key is reconstructed by concatenating the
/// root-to-node edge labels.
pub(crate) struct RevRangeIter<'a, P, C, V>
where
  P: SharedPointerKind,
{
  stack: Vec<RangeFrame<'a, P, C, V>>,
  lower: Bound<Vec<C>>,
  done: bool,
}

impl<P, C, V> RevRangeIter<'_, P, C, V>
where
  P: SharedPointerKind,
{
  #[inline]
  pub(crate) const fn empty() -> Self {
    Self {
      stack: Vec::new(),
      lower: Bound::Unbounded,
      done: true,
    }
  }
}

impl<'a, P, C, V> Iterator for RevRangeIter<'a, P, C, V>
where
  C: Ord + Clone,
  P: SharedPointerKind,
{
  type Item = (Vec<C>, &'a V);

  fn next(&mut self) -> Option<Self::Item> {
    if self.done {
      return None;
    }
    while let Some(frame) = self.stack.pop() {
      match frame {
        RangeFrame::Node { node, key } => {
          // Descending: the node's own value sorts before all its descendants, so
          // push it first (deepest, yielded last) and push children in ascending
          // order so the largest lands on top and is visited first.
          if let Some(value) = node.value.as_ref() {
            self.stack.push(RangeFrame::Yield {
              key: dup_key::<C>(&key),
              value,
            });
          }
          for edge in node.children().iter() {
            let mut child_key = dup_key::<C>(&key);
            extend_key::<C>(&mut child_key, &edge.label);
            self.stack.push(RangeFrame::Node {
              node: &edge.child,
              key: child_key,
            });
          }
        }
        RangeFrame::Yield { key, value } => {
          // Entries arrive in descending order, so the first key below the lower
          // bound ends iteration: nothing remaining can be within range.
          let within = match &self.lower {
            Bound::Unbounded => true,
            Bound::Included(lb) => key.cmp(lb) != Ordering::Less,
            Bound::Excluded(lb) => key.cmp(lb) == Ordering::Greater,
          };
          if within {
            return Some((key, value));
          }
          self.done = true;
          self.stack.clear();
          return None;
        }
      }
    }
    self.done = true;
    None
  }
}
