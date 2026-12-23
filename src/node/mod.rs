//! The shared persistent-radix algorithm core.
//!
//! Both tries use the same algorithm. The pointer kind selects atomic or
//! single-threaded ownership, and the root supplies the allocator for all
//! nodes, labels, traversal stacks and returned buffers.
//!
//! # Panic safety
//!
//! Mutations stage fallible component comparisons and component or value
//! clones before detaching a subtree. Re-compression extends the existing edge
//! in place without cloning components or the allocator.
//!
//! On a unique node, `upsert_with` moves the old value into the callback.
//! If the callback unwinds, guards remove that entry and restore the length
//! and compressed shape. On a shared node, the callback receives a clone,
//! so a panic leaves the entry intact. These guarantees assume non-panicking
//! destructors and non-panicking allocation, growth and deallocation.
//!
//! Tearing a trie down needs no such assumption: if a destructor or a
//! deallocation unwinds, every other value is still dropped once and every block
//! freed.

use core::{alloc::Allocator, cmp::Ordering, fmt, iter::FusedIterator, ops::Bound};
use std::vec::Vec;

use crate::RadixKey;

mod label;
mod ptr;
#[cfg(test)]
mod tests;

use label::Label;
use ptr::Counter;
pub(crate) use ptr::{ArcKind, Link, RcKind};

pub(crate) fn collect_in<T, A: Allocator>(
  items: impl IntoIterator<Item = T>,
  alloc: A,
) -> Vec<T, A> {
  let iter = items.into_iter();
  let mut out = Vec::with_capacity_in(iter.size_hint().0, alloc);
  out.extend(iter);
  out
}

pub(crate) fn materialize_bound<K: RadixKey + ?Sized, A: Allocator + Clone>(
  bound: Bound<&K>,
  alloc: &A,
) -> Bound<Vec<K::Owned, A>> {
  bound.map(|k| collect_in(k.components().map(K::to_owned), alloc.clone()))
}

/// Fanout above which a node keeps a packed first-component index (see
/// [`Node::firsts`]). At or under it, binary-searching the edges directly touches
/// only a cache line or two anyway, so the index would buy nothing — skipping it
/// keeps the common small node leaner and its copy-on-write clone free of the
/// index allocation.
const FIRSTS_THRESHOLD: usize = 8;

/// Subtree root and reconstructed prefix key returned by [`Node::prefix_anchor`].
struct PrefixAnchor<'a, P: Counter, C, V, A: Allocator> {
  node: &'a Node<P, C, V, A>,
  key: Vec<C, A>,
  include_self: bool,
}

/// Only wide nodes allocate a second buffer for the packed search index.
type Children<P, C, V, A> = Vec<Edge<P, C, V, A>, A>;
type PathEntries<'a, C, V, A> = Vec<(Vec<C, A>, &'a V), A>;

/// Formats the remaining items of a cloneable iterator as a debug list.
pub(crate) struct DebugIter<'a, I>(pub(crate) &'a I);

impl<I> fmt::Debug for DebugIter<'_, I>
where
  I: Iterator + Clone,
  I::Item: fmt::Debug,
{
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_list().entries(self.0.clone()).finish()
  }
}

/// How a node's `firsts` index must change for a child insertion, as computed by
/// [`Node::firsts_with_inserted`] ahead of the children splice: unchanged (fanout
/// stays under the threshold), replaced by a freshly built index (the insert
/// crosses the threshold), or spliced in place with one component (already
/// indexed). Both vectors have space reserved before the splice.
enum FirstsUpdate<C, A: Allocator> {
  Keep,
  Build(Vec<C, A>),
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

/// A stack that allocates only for what comes after its first `N` items.
struct SmallStack<T, const N: usize, A: Allocator> {
  first: [Option<T>; N],
  len: usize,
  rest: Vec<T, A>,
}

impl<T, const N: usize, A: Allocator> SmallStack<T, N, A> {
  #[inline]
  fn new_in(alloc: A) -> Self {
    Self {
      first: [const { None }; N],
      len: 0,
      rest: Vec::new_in(alloc),
    }
  }

  #[inline]
  fn push(&mut self, item: T) {
    if let Some(slot) = self.first.get_mut(self.len) {
      *slot = Some(item);
      self.len += 1;
    } else {
      self.rest.push(item);
    }
  }

  #[inline]
  fn pop(&mut self) -> Option<T> {
    self.rest.pop().or_else(|| {
      self.len = self.len.checked_sub(1)?;
      self.first[self.len].take()
    })
  }
}

/// Empties a vector when it goes. The vector is empty before the first item is
/// dropped.
struct ClearOnDrop<'a, T, A: Allocator>(&'a mut Vec<T, A>);

impl<T, A: Allocator> Drop for ClearOnDrop<'_, T, A> {
  #[inline]
  fn drop(&mut self) {
    self.0.clear();
  }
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
struct NormalizeOnUnwind<'a, P: Counter, C, V, A: Allocator> {
  node: &'a mut Node<P, C, V, A>,
  index: usize,
}

impl<P: Counter, C, V, A: Allocator> Drop for NormalizeOnUnwind<'_, P, C, V, A> {
  fn drop(&mut self) {
    normalize_child(self.node, self.index);
    debug_assert!(self.node.firsts_shape_ok());
  }
}

/// An edge from a parent node to a child, carrying the path-compressed label.
///
/// The label lives in the parent (edge-in-parent), so splitting an edge never
/// rewrites the child subtree's stored values — it only re-labels the edge and
/// reparents the existing (shared) child.
pub(crate) struct Edge<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  pub(crate) label: Label<C, A>,
  pub(crate) child: Link<P, C, V, A>,
}

// A clone is taken only when a node is shared between versions (refcount > 1),
// i.e. on a real copy-on-write of that path.
impl<P, C, V, A> Clone for Edge<P, C, V, A>
where
  C: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    let child = self.child.clone();
    debug_assert!(self.child.ptr_eq(&child));
    Self {
      label: self.label.clone(),
      child,
    }
  }
}

/// A node in the trie. Values are stored inline as `Option<V>`; child edges and the
/// wide-node packed first-component index live inline as `Vec` so lookups stay
/// single-hop with no extra pointer indirection.
pub(crate) struct Node<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  pub(crate) value: Option<V>,
  pub(crate) children: Children<P, C, V, A>,
  /// Packed first components of the child edges, populated only when
  /// `children.len() > FIRSTS_THRESHOLD`.
  ///
  /// Invariant: empty iff `children.len() <= FIRSTS_THRESHOLD`; otherwise
  /// `firsts.len() == children.len()` and `firsts[i] == children[i].label[0]`.
  pub(crate) firsts: Vec<C, A>,
}

impl<P, C, V, A> Clone for Node<P, C, V, A>
where
  C: Clone,
  V: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    self.clone_with_value(self.value.clone())
  }
}

impl<P, C, V, A> Node<P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn leaf(value: V, alloc: &A) -> Self {
    Self::with_children(Some(value), Vec::new_in(alloc.clone()))
  }

  #[inline]
  fn with_children(value: Option<V>, children: Children<P, C, V, A>) -> Self {
    Self {
      value,
      firsts: Vec::new_in(children.allocator().clone()),
      children,
    }
  }

  /// Clones this node's child edges and `firsts` index with a caller-supplied
  /// `value`, without cloning `self.value`.
  #[inline]
  fn clone_with_value(&self, value: Option<V>) -> Self
  where
    C: Clone,
  {
    Self {
      value,
      children: self.children.clone(),
      firsts: self.firsts.clone(),
    }
  }

  /// Iterates references to every value in this subtree, in key order.
  #[inline]
  fn value_iter(&self, max_remaining: usize) -> ValueIter<'_, P, C, V, A> {
    ValueIter::from_stack(collect_in([self], self.allocator().clone()), max_remaining)
  }

  /// Iterates references to every value in this subtree, in reverse key order.
  #[inline]
  fn rev_value_iter(&self, max_remaining: usize) -> RevValueIter<'_, P, C, V, A> {
    RevValueIter {
      stack: collect_in([RevFrame::Node(self)], self.allocator().clone()),
      max_remaining,
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Node<P, C, V, A> {
  #[inline]
  fn allocator(&self) -> &A {
    self.children.allocator()
  }

  #[inline]
  pub(crate) fn children(&self) -> &[Edge<P, C, V, A>] {
    &self.children
  }

  #[inline]
  pub(crate) fn children_mut(&mut self) -> &mut [Edge<P, C, V, A>] {
    &mut self.children
  }

  /// Inserts a child edge at `insert_at` and applies the precomputed `firsts` update.
  #[inline]
  fn insert_child_edge(
    &mut self,
    insert_at: usize,
    edge: Edge<P, C, V, A>,
    update: FirstsUpdate<C, A>,
  ) {
    self.children.reserve(1);
    if matches!(update, FirstsUpdate::Splice(_)) {
      self.firsts.reserve(1);
    }
    self.children.insert(insert_at, edge);
    match update {
      FirstsUpdate::Keep => {}
      FirstsUpdate::Build(packed) => self.firsts = packed,
      FirstsUpdate::Splice(first) => self.firsts.insert(insert_at, first),
    }
  }

  /// Release the packed index when fanout drops back to the threshold.
  #[inline]
  fn remove_child_edge(&mut self, i: usize) {
    // Dropped last: a destructor below the edge can unwind.
    let _edge = self.children.remove(i);
    if self.firsts.is_empty() {
      return;
    }
    if self.children.len() <= FIRSTS_THRESHOLD {
      self.firsts.clear();
      self.firsts.shrink_to_fit();
    } else {
      self.firsts.remove(i);
    }
  }

  /// Counts values stored in this subtree (this node plus all descendants).
  ///
  /// The depth of the trie does not matter: what is still to be visited waits in a
  /// stack that allocates only when more than 16 levels have edges left.
  pub(crate) fn count(&self) -> usize {
    let mut total = usize::from(self.value.is_some());
    let mut edges = self.children.iter();
    let mut waiting = SmallStack::<_, 16, _>::new_in(self.allocator());
    loop {
      let Some(edge) = edges.next() else {
        match waiting.pop() {
          Some(above) => edges = above,
          None => return total,
        }
        continue;
      };
      total += usize::from(edge.child.value.is_some());
      if !edge.child.children.is_empty() {
        let above = core::mem::replace(&mut edges, edge.child.children.iter());
        // Nothing to come back for behind a last edge, so a chain needs no stack.
        if !above.as_slice().is_empty() {
          waiting.push(above);
        }
      }
    }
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
  fn firsts_with_inserted(&self, i: usize, first: C) -> FirstsUpdate<C, A>
  where
    C: Clone,
    A: Clone,
  {
    let new_len = self.children.len() + 1;
    if new_len <= FIRSTS_THRESHOLD {
      return FirstsUpdate::Keep;
    }
    if self.firsts.is_empty() {
      // Crossing the threshold: build the index from the edges, with the new
      // component already in place.
      let mut packed = Vec::with_capacity_in(new_len, self.children.allocator().clone());
      packed.extend(self.children[..i].iter().map(|edge| edge.label[0].clone()));
      packed.push(first);
      packed.extend(self.children[i..].iter().map(|edge| edge.label[0].clone()));
      FirstsUpdate::Build(packed)
    } else {
      FirstsUpdate::Splice(first)
    }
  }

  /// Checks the canonical (path-compressed) invariants for a subtree rooted here:
  /// no edge label is empty, the first-component mirror is in sync, and every
  /// non-root node without a value has two children or more. `is_root` exempts
  /// the root, which is never merged.
  #[cfg(test)]
  pub(crate) fn is_canonical(&self, is_root: bool) -> bool
  where
    C: PartialEq,
  {
    let mut nodes = std::vec![(self, is_root)];
    while let Some((node, is_root)) = nodes.pop() {
      if !is_root && node.value.is_none() && node.children.len() < 2 {
        return false;
      }
      if !node.firsts_synced() {
        return false;
      }
      for edge in &node.children {
        if edge.label.is_empty() {
          return false;
        }
        nodes.push((&*edge.child, false));
      }
    }
    true
  }
}

impl<P, C, V, A> Node<P, C, V, A>
where
  C: Ord,
  P: Counter,
  A: Allocator,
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
        .binary_search_by(|edge| edge.label.first_component().cmp(first))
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
        .binary_search_by(|edge| K::compare(edge.label.first_component(), first.clone()))
    } else {
      self
        .firsts
        .binary_search_by(|stored| K::compare(stored, first.clone()))
    }
  }

  /// Returns a reference to the value stored at exactly the components yielded by
  /// `key`, if any. Zero allocation: `key` is walked lazily.
  pub(crate) fn get<'k, K, I>(&self, mut key: I) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    while let Some(first) = key.next() {
      let i = node.child_index_cmp::<K>(first).ok()?;
      let edge = &node.children()[i];
      // The child search already matched the first component.
      let (_, rest) = edge.label.as_slice().split_first()?;
      for c in rest {
        let item = key.next()?;
        if K::compare(c, item) != Ordering::Equal {
          return None;
        }
      }
      node = &edge.child;
    }
    node.value.as_ref()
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

  /// The edges covering all strict descendants, borrowed so an existence
  /// check needs neither an iterator stack nor an allocator clone.
  fn descendant_edges<'k, K, I>(&self, key: I) -> &[Edge<P, C, V, A>]
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    while let Some(first) = key.peek() {
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return &[];
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      if match_prefix::<K, _>(label, &mut key) == label.len() {
        node = &edge.child;
      } else if key.peek().is_none() {
        // The prefix ends mid-edge, so the child itself is a strict descendant.
        return core::slice::from_ref(edge);
      } else {
        return &[];
      }
    }
    node.children()
  }
}

impl<P: Counter, C: Ord, V, A: Allocator + Clone> Node<P, C, V, A> {
  /// Collects references to the values of every stored key that is a prefix of
  /// `key`, inclusive of an exact match, in root-to-`key` order.
  pub(crate) fn ancestors<'k, K, I>(&self, key: I) -> Vec<&V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut found = Vec::new_in(self.allocator().clone());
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
  pub(crate) fn ancestor_entries<'k, K, I>(&self, key: I) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let mut found = Vec::new_in(self.allocator().clone());
    let mut acc: Vec<C, A> = Vec::new_in(self.allocator().clone());
    let mut node = self;
    let mut key = key.peekable();
    loop {
      if let Some(v) = node.value.as_ref() {
        found.push((acc.clone(), v));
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
      acc.extend_from_slice(label);
      node = &edge.child;
    }
    found
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// key order.
  #[inline]
  pub(crate) fn descendant_iter<'k, K, I>(
    &self,
    key: I,
    max_remaining: usize,
  ) -> ValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    // `ValueIter` pops from the back, so the seed roots (collected in ascending
    // first-component order) are reversed to make the smallest subtree pop first.
    let mut roots = self.descendant_roots::<K, _>(key);
    if roots.is_empty() {
      return ValueIter::from_stack(roots, 0);
    }
    roots.reverse();
    ValueIter::from_stack(roots, max_remaining)
  }

  /// Returns the subtree roots whose union is exactly the *strict* descendants of
  /// `key` (the value at `key` itself is excluded).
  fn descendant_roots<'k, K, I>(&self, key: I) -> Vec<&Node<P, C, V, A>, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let edges = self.descendant_edges::<K, _>(key);
    collect_in(
      edges.iter().map(|edge| &*edge.child),
      self.allocator().clone(),
    )
  }

  /// Returns the smallest key in this subtree (component lexicographic order) and
  /// its value. A node's own value precedes all its descendants, so the minimum is
  /// found by taking each node's value if present, else descending into its
  /// smallest (first) child.
  fn minimum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C, A> = Vec::new_in(self.allocator().clone());
    loop {
      if let Some(v) = node.value.as_ref() {
        return Some((key, v));
      }
      let edge = node.children().first()?;
      key.extend_from_slice(&edge.label);
      node = &edge.child;
    }
  }

  /// Returns the largest key in this subtree (component lexicographic order) and
  /// its value. Every descendant outranks a node's own value, so the maximum lives
  /// in the largest (last) child whenever one exists, and is a node's own value
  /// only at a childless leaf.
  fn maximum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C, A> = Vec::new_in(self.allocator().clone());
    loop {
      match node.children().last() {
        Some(edge) => {
          key.extend_from_slice(&edge.label);
          node = &edge.child;
        }
        None => return node.value.as_ref().map(|v| (key, v)),
      }
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// reverse key order.
  #[inline]
  fn descendant_rev_iter<'k, K, I>(
    &self,
    key: I,
    max_remaining: usize,
  ) -> RevValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let roots = self.descendant_roots::<K, _>(key);
    let max_remaining = if roots.is_empty() { 0 } else { max_remaining };
    RevValueIter::from_nodes(roots, max_remaining)
  }

  /// Builds an ascending cursor over the entries whose key lies within
  /// `[lower, upper]` (each end honoring its [`Bound`] kind). The lower bound is
  /// resolved eagerly here (descending the trie and seeding only the subtrees at
  /// or past it); the upper bound is checked lazily as the cursor advances.
  fn range_iter(
    &self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
    max_remaining: usize,
  ) -> RangeIter<'_, P, C, V, A>
  where
    C: Clone,
  {
    let mut front = Vec::new_in(self.allocator().clone());
    let key = Vec::new_in(self.allocator().clone());
    match &lower {
      Bound::Unbounded => front.push(RangeFrame::Node { node: self, key }),
      Bound::Included(lb) => seed_lower(&mut front, self, key, lb, true),
      Bound::Excluded(lb) => seed_lower(&mut front, self, key, lb, false),
    }
    let done = front.is_empty();
    RangeIter {
      front,
      upper,
      done,
      back: None,
      max_remaining: if done { 0 } else { max_remaining },
    }
  }

  /// Builds a *descending* cursor over the entries whose key lies within
  /// `[lower, upper]` (the mirror of [`range_iter`](Self::range_iter)). The upper
  /// bound is resolved eagerly (via [`seed_upper`], seeding only the subtrees at or
  /// below it); the lower bound is checked lazily as the cursor advances downward.
  fn rev_range_iter(
    &self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
    max_remaining: usize,
  ) -> RevRangeIter<'_, P, C, V, A>
  where
    C: Clone,
  {
    let mut stack = Vec::new_in(self.allocator().clone());
    let key = Vec::new_in(self.allocator().clone());
    match &upper {
      Bound::Unbounded => stack.push(RangeFrame::Node { node: self, key }),
      Bound::Included(ub) => seed_upper(&mut stack, self, key, ub, true),
      Bound::Excluded(ub) => seed_upper(&mut stack, self, key, ub, false),
    }
    let done = stack.is_empty();
    RevRangeIter {
      stack,
      lower,
      done,
      max_remaining: if done { 0 } else { max_remaining },
    }
  }

  /// Descends to the node whose subtree is exactly the keys having `key` as a
  /// prefix (inclusive of the key itself): the node reached when `key` is fully
  /// consumed at a node boundary, or the child at the far end of the edge when
  /// `key` ends mid-edge. `None` if no key has `key` as a prefix.
  fn prefix_node<'k, K, I>(&self, key: I) -> Option<&Node<P, C, V, A>>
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
  fn descendant_iter_inclusive<'k, K, I>(
    &self,
    key: I,
    max_remaining: usize,
  ) -> ValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let Some(node) = self.prefix_node::<K, _>(key) else {
      return ValueIter::empty(self.allocator().clone());
    };
    ValueIter::from_stack(collect_in([node], self.allocator().clone()), max_remaining)
  }

  /// Descends to the subtree root covering entries with `key` as a prefix.
  /// Returns `None` if no stored key has `key` as a prefix.
  fn prefix_anchor<'k, K, I>(&self, key: I, inclusive: bool) -> Option<PrefixAnchor<'_, P, C, V, A>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let mut node = self;
    let mut acc: Vec<C, A> = Vec::new_in(self.allocator().clone());
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        if !inclusive && node.children().is_empty() {
          return None;
        }
        return Some(PrefixAnchor {
          node,
          key: acc,
          include_self: inclusive,
        });
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return None;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared == label.len() {
        acc.extend_from_slice(label);
        node = &edge.child;
      } else if key.peek().is_none() {
        // `key` ends mid-edge: the whole child subtree carries the prefix, and its
        // key strictly extends `key`, so inclusive and strict agree here.
        acc.extend_from_slice(label);
        return Some(PrefixAnchor {
          node: &edge.child,
          key: acc,
          include_self: true,
        });
      } else {
        return None;
      }
    }
  }

  /// Forward `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), in ascending key order.
  fn prefix_range_iter<'k, K, I>(
    &self,
    key: I,
    inclusive: bool,
    max_remaining: usize,
  ) -> RangeIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let Some(anchor) = self.prefix_anchor::<K, _>(key, inclusive) else {
      return RangeIter::empty(self.allocator().clone());
    };
    let front = if anchor.include_self {
      collect_in(
        [RangeFrame::Node {
          node: anchor.node,
          key: anchor.key,
        }],
        self.allocator().clone(),
      )
    } else {
      // `RangeIter` pops from the top, so push children largest-first for ascending output.
      let mut stack = Vec::with_capacity_in(anchor.node.children().len(), self.allocator().clone());
      for edge in anchor.node.children().iter().rev() {
        stack.push(RangeFrame::Node {
          node: &edge.child,
          key: key_with_label(&anchor.key, &edge.label),
        });
      }
      stack
    };
    RangeIter {
      front,
      upper: Bound::Unbounded,
      done: false,
      back: None,
      max_remaining,
    }
  }

  /// Reverse `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), in descending key order.
  fn prefix_rev_range_iter<'k, K, I>(
    &self,
    key: I,
    inclusive: bool,
    max_remaining: usize,
  ) -> RevRangeIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let Some(anchor) = self.prefix_anchor::<K, _>(key, inclusive) else {
      return RevRangeIter::empty(self.allocator().clone());
    };
    let stack = if anchor.include_self {
      collect_in(
        [RangeFrame::Node {
          node: anchor.node,
          key: anchor.key,
        }],
        self.allocator().clone(),
      )
    } else {
      // `RevRangeIter` pops from the top, so push children smallest-first for descending output.
      let mut stack = Vec::with_capacity_in(anchor.node.children().len(), self.allocator().clone());
      for edge in anchor.node.children().iter() {
        stack.push(RangeFrame::Node {
          node: &edge.child,
          key: key_with_label(&anchor.key, &edge.label),
        });
      }
      stack
    };
    RevRangeIter {
      stack,
      lower: Bound::Unbounded,
      done: false,
      max_remaining,
    }
  }
}

impl<P: Counter, C: Clone, V: Clone, A: Allocator + Clone> Node<P, C, V, A> {
  /// Keeps the shared link installed until the entire edit succeeds, so an edit
  /// that unwinds leaves the trie as it was.
  #[inline]
  fn edit_shared<R>(
    link: &mut Link<P, C, V, A>,
    alloc: &A,
    edit: impl FnOnce(&mut Self) -> R,
  ) -> R {
    let mut copy = Link::new_in((**link).clone(), alloc.clone());
    let node = copy.get_mut().expect("fresh node is uniquely owned");
    let result = edit(node);
    *link = copy;
    result
  }

  #[inline]
  fn edit<R>(link: &mut Link<P, C, V, A>, alloc: &A, edit: impl FnOnce(&mut Self) -> R) -> R {
    match link.get_mut() {
      Some(node) => edit(node),
      None => Self::edit_shared(link, alloc, edit),
    }
  }

  /// A detached copy must also stage the length change until it is installed.
  #[inline]
  fn edit_subtree(
    link: &mut Link<P, C, V, A>,
    alloc: &A,
    len: &mut usize,
    unlink: impl FnOnce(&mut Self, &mut usize) -> usize,
  ) -> usize {
    if let Some(node) = link.get_mut() {
      return unlink(node, len);
    }
    let mut next_len = *len;
    let removed = Self::edit_shared(link, alloc, |node| unlink(node, &mut next_len));
    *len = next_len;
    removed
  }
}

impl<P, C, V, A> Node<P, C, V, A>
where
  C: Ord + Clone,
  V: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  /// Inserts `value` at the components yielded by `key` in the subtree rooted at
  /// `node_ptr`, copying on write. Returns the previous value if the exact key was
  /// already set.
  ///
  /// `key` is consumed lazily (mirroring the read path): only the components
  /// actually STORED — the new leaf's or split-suffix label — are cloned, so no
  /// whole-key `Vec` is materialized.
  pub(crate) fn insert<'k, K, I>(
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    value: V,
  ) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    Self::edit(node_ptr, alloc, |node| {
      Self::insert_mut::<K, _>(node, alloc, key, value)
    })
  }

  fn insert_mut<'k, K, I>(
    node: &mut Self,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    value: V,
  ) -> Option<V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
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
        let label: Label<C, A> = Label::from_iter_in(key.map(K::to_owned), alloc.clone());
        // Prepare the packed index and leaf before splicing the new edge.
        let update = node.firsts_with_inserted(insert_at, label[0].clone());
        let edge = Edge {
          label,
          child: Link::new_in(Self::leaf(value, alloc), alloc.clone()),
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
      return Self::insert::<K, _>(&mut node.children_mut()[i].child, alloc, key, value);
    }

    // Split edge `i` at `shared`. Build the COMPLETE replacement `mid` subtree —
    // its label clones, the reused old child (an O(1) pointer clone), the new
    // leaf, and the sorted child order — while edge `i` is still installed. Every
    // fallible step (collecting `key_rest`, the `head`/`tail` clones, the leaf
    // allocation, the user `Ord` that orders the two children) therefore runs
    // before anything is detached, so an unwind leaves the trie and `len`
    // untouched. Only the final single move splices `mid` in, dropping the old
    // edge (whose child was already cloned, so no subtree is lost).
    let key_rest: Label<C, A> = Label::from_iter_in(key.map(K::to_owned), alloc.clone());
    let (head, tail) = node.children()[i].label.split_at(shared);
    let head: Label<C, A> = Label::from_slice_cloned_in(head, alloc.clone());
    let tail: Label<C, A> = Label::from_slice_cloned_in(tail, alloc.clone());
    let old_child_edge = Edge {
      label: tail,
      child: node.children()[i].child.clone(),
    };

    // The mid node has at most two children — under the threshold, so no index.
    let mid_node = if key_rest.is_empty() {
      // The new key ends exactly at the split point: value lives on `mid`.
      Self::with_children(Some(value), collect_in([old_child_edge], alloc.clone()))
    } else {
      // The new key diverges from the old child within this edge: two children in
      // sorted order.
      let new_leaf = Edge {
        label: key_rest,
        child: Link::new_in(Self::leaf(value, alloc), alloc.clone()),
      };
      if new_leaf.label[0] < old_child_edge.label[0] {
        Self::with_children(None, collect_in([new_leaf, old_child_edge], alloc.clone()))
      } else {
        Self::with_children(None, collect_in([old_child_edge, new_leaf], alloc.clone()))
      }
    };

    // `head` keeps the original label's first component (`shared >= 1`), so the
    // packed index (when this node has one) still matches after the splice.
    node.children_mut()[i] = Edge {
      label: head,
      child: Link::new_in(mid_node, alloc.clone()),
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
  /// shared node **before** any [`make_mut`](Link::make_mut_in), so an absent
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
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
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
      return node_ptr.make_mut_in(alloc).value.take();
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
    if let Some(node) = node_ptr.get_mut() {
      let removed = Self::remove::<K, _>(&mut node.children_mut()[i].child, alloc, key);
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
    let removed = Self::remove::<K, _>(&mut child, alloc, key)?;
    // A descendant changed: copy this node now and splice the rebuilt child.
    let node = node_ptr.make_mut_in(alloc);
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
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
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
      if let Some(node) = node_ptr.get_mut() {
        node.value = None;
      } else {
        *node_ptr = Link::new_in(node_ptr.clone_with_value(None), alloc.clone());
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
        let node = node_ptr.make_mut_in(alloc);
        node.remove_child_edge(i);
        debug_assert!(node.firsts_shape_ok());
        return true;
      }
    }

    if let Some(node) = node_ptr.get_mut() {
      let deleted = Self::delete_exact::<K, _>(&mut node.children_mut()[i].child, alloc, key);
      if deleted {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      return deleted;
    }

    let mut child = node_ptr.children()[i].child.clone();
    if !Self::delete_exact::<K, _>(&mut child, alloc, key) {
      return false;
    }
    let node = node_ptr.make_mut_in(alloc);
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
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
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
        node_ptr.make_mut_in(alloc).value = Some(value);
        return UpsertOutcome::Inserted;
      }

      if let Some(node) = node_ptr.get_mut() {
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
      *node_ptr = Link::new_in(node_ptr.clone_with_value(next), alloc.clone());
      return outcome;
    }

    let first = key.peek().expect("key has a next component").clone();
    let i = match node_ptr.child_index_cmp::<K>(first) {
      Err(insert_at) => {
        // Capture the remaining key as owned components before invoking `f(None)`,
        // then re-verify strict neighbor order afterward in case `Owned` carries
        // aliased interior mutability (e.g. `Rc<Cell<_>>`) that `f` mutated.
        // Copy-on-write stays deferred until `Some(value)` validates.
        let label: Label<C, A> = Label::from_iter_in(key.map(K::to_owned), alloc.clone());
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
          child: Link::new_in(Self::leaf(value, alloc), alloc.clone()),
        };
        Self::edit(node_ptr, alloc, |node| {
          node.insert_child_edge(insert_at, edge, update);
          debug_assert!(node.firsts_shape_ok());
        });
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
      let key_rest: Label<C, A> = Label::from_iter_in(key.map(K::to_owned), alloc.clone());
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
      let head: Label<C, A> = Label::from_slice_cloned_in(head, alloc.clone());
      let tail: Label<C, A> = Label::from_slice_cloned_in(tail, alloc.clone());
      let old_child_edge = Edge {
        label: tail,
        child: node_ptr.children()[i].child.clone(),
      };
      let mid_node = match ord {
        None => Self::with_children(Some(value), collect_in([old_child_edge], alloc.clone())),
        Some(Ordering::Less) => {
          let new_leaf = Edge {
            label: key_rest,
            child: Link::new_in(Self::leaf(value, alloc), alloc.clone()),
          };
          Self::with_children(None, collect_in([new_leaf, old_child_edge], alloc.clone()))
        }
        Some(Ordering::Greater | Ordering::Equal) => {
          let new_leaf = Edge {
            label: key_rest,
            child: Link::new_in(Self::leaf(value, alloc), alloc.clone()),
          };
          Self::with_children(None, collect_in([old_child_edge, new_leaf], alloc.clone()))
        }
      };
      let replacement = Edge {
        label: head,
        child: Link::new_in(mid_node, alloc.clone()),
      };
      let node = node_ptr.make_mut_in(alloc);
      node.children_mut()[i] = replacement;
      debug_assert!(node.firsts_shape_ok());
      return UpsertOutcome::Inserted;
    }

    if let Some(node) = node_ptr.get_mut() {
      let guard = NormalizeOnUnwind { node, index: i };
      let outcome =
        Self::upsert_with::<K, _, _>(&mut guard.node.children_mut()[i].child, alloc, key, len, f);
      if outcome != UpsertOutcome::Removed {
        core::mem::forget(guard);
      }
      return outcome;
    }

    let mut child = node_ptr.children()[i].child.clone();
    let outcome = Self::upsert_with::<K, _, _>(&mut child, alloc, key, len, f);
    if outcome == UpsertOutcome::Unchanged {
      return UpsertOutcome::Unchanged;
    }
    let node = node_ptr.make_mut_in(alloc);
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
  /// Unique nodes adjust `len` at the unlink, before re-compression. A shared
  /// path stages both the copied subtree and its new length until the edit
  /// succeeds. Callers capture any values they need before unlinking.
  pub(crate) fn unlink_descendants<'k, K, I>(
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    Self::edit_subtree(node_ptr, alloc, len, |node, len| {
      Self::unlink_descendants_mut::<K, _>(node, alloc, key, len)
    })
  }

  fn unlink_descendants_mut<'k, K, I>(
    node: &mut Self,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    if key.peek().is_none() {
      // `key` ends here: every child subtree is a strict descendant — drop them.
      let removed: usize = node.children().iter().map(|edge| edge.child.count()).sum();
      *len -= removed;
      // The children go last: a destructor below them can unwind.
      let _children = ClearOnDrop(&mut node.children);
      if !node.firsts.is_empty() {
        node.firsts.clear();
        node.firsts.shrink_to_fit();
      }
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
      let removed =
        Self::unlink_descendants::<K, _>(&mut node.children_mut()[i].child, alloc, key, len);
      if removed > 0 {
        normalize_child(node, i);
        debug_assert!(node.firsts_shape_ok());
      }
      removed
    } else if key.peek().is_none() {
      // `key` ends mid-edge: the whole child subtree is strict descendants.
      // Counted before anything changes, so `len` is corrected with the unlink.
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
  /// The inclusive counterpart to [`Self::unlink_descendants`] unlinks the
  /// edge at its parent so no removed value is cloned. The key must be
  /// non-empty because [`Root`] handles the empty prefix by dropping its root.
  pub(crate) fn unlink_prefix<'k, K, I>(
    node_ptr: &mut Link<P, C, V, A>,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    Self::edit_subtree(node_ptr, alloc, len, |node, len| {
      Self::unlink_prefix_mut::<K, _>(node, alloc, key, len)
    })
  }

  fn unlink_prefix_mut<'k, K, I>(
    node: &mut Self,
    alloc: &A,
    key: &mut core::iter::Peekable<I>,
    len: &mut usize,
  ) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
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
      // inclusive (node + descendants) and comes before any change, so `len` is
      // corrected together with the removal. Checked before the descend case so a
      // `key` ending exactly at the child node boundary unlinks here rather than
      // recursing into (and copying) the target.
      let removed = node.children()[i].child.count();
      *len -= removed;
      node.remove_child_edge(i);
      debug_assert!(node.firsts_shape_ok());
      removed
    } else if shared == label_len {
      // Whole label consumed and `key` continues: recurse, then re-canonicalize
      // this node (which may now have a pruned-empty or single-child child).
      let removed = Self::unlink_prefix::<K, _>(&mut node.children_mut()[i].child, alloc, key, len);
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
pub(crate) struct Root<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  // `None` is the empty trie; the root node is allocated lazily on first insert
  // so that `new` is `const` (a refcounted allocation is not a `const` op).
  root: Option<Link<P, C, V, A>>,
  len: usize,
  alloc: A,
}

// O(1) clone — no `V: Clone` (the pointer is bumped, values are not touched).
impl<P, C, V, A> Clone for Root<P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      root: self.root.clone(),
      len: self.len,
      alloc: self.alloc.clone(),
    }
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  /// Creates an empty trie. `const`: no allocation until the first insert.
  #[inline]
  pub(crate) const fn new_in(alloc: A) -> Self {
    Self {
      root: None,
      len: 0,
      alloc,
    }
  }

  #[inline]
  pub(crate) const fn allocator(&self) -> &A {
    &self.alloc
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
    self.len = 0;
    self.root = None;
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  C: Ord,
  P: Counter,
  A: Allocator,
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
}

impl<P: Counter, C: Ord, V, A: Allocator + Clone> Root<P, C, V, A> {
  /// Iterates references to every value in the trie, in key order.
  #[inline]
  pub(crate) fn values(&self) -> ExactValueIter<'_, P, C, V, A> {
    match self.root.as_ref().filter(|_| self.len > 0) {
      Some(root) => ExactValueIter::new(root, self.len),
      None => ExactValueIter::empty(self.alloc.clone()),
    }
  }

  /// Iterates references to the values of `key`'s ancestors (inclusive).
  #[inline]
  pub(crate) fn ancestors<'a, 'k, K, I>(&'a self, key: I) -> SliceIter<'a, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref().filter(|_| self.len > 0) {
      Some(root) => SliceIter::new(root.ancestors::<K, _>(key)),
      None => SliceIter::new(Vec::new_in(self.alloc.clone())),
    }
  }

  /// Iterates references to the values of `key`'s strict descendants.
  #[inline]
  pub(crate) fn descendants<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_iter::<K, _>(key, self.len),
      None => ValueIter::empty(self.alloc.clone()),
    }
  }

  /// Returns the smallest key (component lexicographic order) and its value.
  #[inline]
  pub(crate) fn minimum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    self.root.as_ref()?.minimum()
  }

  /// Returns the largest key (component lexicographic order) and its value.
  #[inline]
  pub(crate) fn maximum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    self.root.as_ref()?.maximum()
  }

  /// Iterates references to every value in the trie, in reverse key order.
  #[inline]
  pub(crate) fn values_rev(&self) -> ExactRevValueIter<'_, P, C, V, A> {
    match self.root.as_ref().filter(|_| self.len > 0) {
      Some(root) => ExactRevValueIter::new(root, self.len),
      None => ExactRevValueIter::empty(self.alloc.clone()),
    }
  }

  /// Iterates references to the values of `key`'s strict descendants, in reverse
  /// key order.
  #[inline]
  pub(crate) fn descendants_rev<'k, K, I>(&self, key: I) -> RevValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_rev_iter::<K, _>(key, self.len),
      None => RevValueIter::empty(self.alloc.clone()),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within
  /// `[lower, upper]`, in ascending key order.
  #[inline]
  pub(crate) fn range(
    &self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
  ) -> RangeIter<'_, P, C, V, A>
  where
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.range_iter(lower, upper, self.len),
      None => RangeIter::empty(self.alloc.clone()),
    }
  }

  /// Iterates `(key, value)` for every entry whose key lies within `[lower, upper]`,
  /// in **descending** key order (the mirror of [`range`](Self::range)).
  #[inline]
  pub(crate) fn rev_range(
    &self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
  ) -> RevRangeIter<'_, P, C, V, A>
  where
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.rev_range_iter(lower, upper, self.len),
      None => RevRangeIter::empty(self.alloc.clone()),
    }
  }

  /// Iterates references to the values of every descendant of `key` **including the
  /// value at `key` itself** (the node-inclusive mirror of
  /// [`descendants`](Self::descendants)).
  #[inline]
  pub(crate) fn descendants_inclusive<'k, K, I>(&self, key: I) -> ValueIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    match self.root.as_ref() {
      Some(root) => root.descendant_iter_inclusive::<K, _>(key, self.len),
      None => ValueIter::empty(self.alloc.clone()),
    }
  }

  /// Forward `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), ascending.
  #[inline]
  pub(crate) fn prefix_entries<'k, K, I>(
    &self,
    key: I,
    inclusive: bool,
  ) -> RangeIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.prefix_range_iter::<K, _>(key, inclusive, self.len),
      None => RangeIter::empty(self.alloc.clone()),
    }
  }

  /// Reverse `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), descending.
  #[inline]
  pub(crate) fn prefix_entries_rev<'k, K, I>(
    &self,
    key: I,
    inclusive: bool,
  ) -> RevRangeIter<'_, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref() {
      Some(root) => root.prefix_rev_range_iter::<K, _>(key, inclusive, self.len),
      None => RevRangeIter::empty(self.alloc.clone()),
    }
  }

  /// Collects `(key, value)` for every stored key that is a prefix of `key`
  /// (inclusive), in root-to-`key` order.
  #[inline]
  pub(crate) fn ancestor_entries<'k, K, I>(&self, key: I) -> PathEntries<'_, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    match self.root.as_ref().filter(|_| self.len > 0) {
      Some(root) => root.ancestor_entries::<K, _>(key),
      None => Vec::new_in(self.alloc.clone()),
    }
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  C: Ord + Clone,
  V: Clone,
  P: Counter,
  A: Allocator + Clone,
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
    let old = if let Some(root) = self.root.as_mut() {
      Node::<P, C, V, A>::insert::<K, _>(root, &self.alloc, &mut key, value)
    } else {
      let mut node = Node::<P, C, V, A>::with_children(None, Vec::new_in(self.alloc.clone()));
      let old = Node::insert_mut::<K, _>(&mut node, &self.alloc, &mut key, value);
      self.root = Some(Link::new_in(node, self.alloc.clone()));
      old
    };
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
    let removed = Node::<P, C, V, A>::remove::<K, _>(root, &self.alloc, &mut key.peekable());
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
      self.clear();
      return true;
    }
    let deleted = Node::<P, C, V, A>::delete_exact::<K, _>(root, &self.alloc, &mut key);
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
    let alloc = &self.alloc;
    let Some(root) = self.root.as_mut() else {
      // Capture the key before `f(None)` for snapshot consistency with non-empty
      // tries while keeping root allocation deferred until `Some(value)`.
      let label: Label<C, A> = Label::from_iter_in(key.map(K::to_owned), alloc.clone());
      if let Some(value) = f(None) {
        let root = if label.is_empty() {
          Node::<P, C, V, A>::leaf(value, alloc)
        } else {
          Node::<P, C, V, A>::with_children(
            None,
            collect_in(
              [Edge {
                label,
                child: Link::new_in(Node::<P, C, V, A>::leaf(value, alloc), alloc.clone()),
              }],
              alloc.clone(),
            ),
          )
        };
        self.root = Some(Link::new_in(root, alloc.clone()));
        self.len = 1;
      }
      return;
    };
    let mut key = key.peekable();
    match Node::<P, C, V, A>::upsert_with::<K, _, _>(root, &self.alloc, &mut key, &mut self.len, f)
    {
      UpsertOutcome::Inserted => self.len += 1,
      UpsertOutcome::Removed => self.len -= 1,
      UpsertOutcome::Unchanged | UpsertOutcome::Replaced => {}
    }
  }

  /// Removes every *strict* descendant of the components yielded by `make_key`
  /// (the value at the key, if any, is kept), returning the number of values
  /// removed. Only retained values on a shared path may need cloning.
  /// Walks `make_key` twice, first to check for descendants and then to unlink.
  pub(crate) fn remove_descendants<'k, K, F, I>(&mut self, make_key: F) -> usize
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    let Some(root) = self.root.as_mut() else {
      return 0;
    };
    // Preserve sharing on a miss without building a traversal stack.
    if root.descendant_edges::<K, _>(make_key()).is_empty() {
      return 0;
    }
    Node::<P, C, V, A>::unlink_descendants::<K, _>(
      root,
      &self.alloc,
      &mut make_key().peekable(),
      &mut self.len,
    )
  }

  /// Removes every *strict* descendant of the components yielded by `make_key` and
  /// returns their values (the value at the key, if any, is kept). Clones values
  /// out before unlinking. Two-pass over `make_key` (capture, then unlink); see
  /// [`Root::remove`] for the contract.
  pub(crate) fn drain_descendants<'k, K, F, I>(&mut self, make_key: F) -> Vec<V, A>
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
    let out = collect_in(
      self.descendants::<K, _>(make_key()).cloned(),
      self.alloc.clone(),
    );
    if out.is_empty() {
      return out;
    }
    // Phase 2: the values are safely captured, so commit the structural change.
    // `unlink_descendants` corrects `len` atomically with the (infallible) unlink.
    if let Some(root) = self.root.as_mut() {
      Node::<P, C, V, A>::unlink_descendants::<K, _>(
        root,
        &self.alloc,
        &mut make_key().peekable(),
        &mut self.len,
      );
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
      self.clear();
      return removed;
    }
    let Some(root) = self.root.as_mut() else {
      return 0;
    };
    // A non-empty prefix can end at a node or partway along its incoming edge.
    if root.prefix_node::<K, _>(make_key()).is_none() {
      return 0;
    }
    Node::<P, C, V, A>::unlink_prefix::<K, _>(
      root,
      &self.alloc,
      &mut make_key().peekable(),
      &mut self.len,
    )
  }

  /// Removes the value at the components yielded by `make_key` *and* every strict
  /// descendant (node-inclusive) and returns their values in ascending key order
  /// (the value at the key itself, if any, first). Clones values out before
  /// unlinking. Two-pass over `make_key` (capture, then unlink); see
  /// [`Root::remove`] for the contract.
  pub(crate) fn drain_prefix<'k, K, F, I>(&mut self, make_key: F) -> Vec<V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    F: Fn() -> I,
    I: Iterator<Item = K::Component<'k>>,
  {
    if make_key().next().is_none() {
      // Whole-trie drain: capture every value (the key is empty, so no key walk is
      // needed), then drop the root pointer outright — no `make_mut`, no re-clone.
      let out = collect_in(self.values().cloned(), self.alloc.clone());
      self.clear();
      return out;
    }
    // Phase 1 (read-only, fallible): clone the value at `key` (which sorts before
    // all descendants) then every strict-descendant value, in ascending key order,
    // BEFORE unlinking anything. A `V::clone` panic here unwinds with the trie and
    // `len` completely untouched. The emptiness check also doubles as the
    // nothing-to-drain guard: an empty result means no copy-on-write.
    let mut out: Vec<V, A> = Vec::new_in(self.alloc.clone());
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
      Node::<P, C, V, A>::unlink_prefix::<K, _>(
        root,
        &self.alloc,
        &mut make_key().peekable(),
        &mut self.len,
      );
    }
    out
  }
}

#[cfg(test)]
impl<P, C, V, A> Root<P, C, V, A>
where
  C: Ord,
  P: Counter,
  A: Allocator,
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
  pub(crate) fn edge_child(&self, first: &C) -> Option<Link<P, C, V, A>> {
    let root = self.root.as_ref()?;
    let i = root.child_index(first).ok()?;
    Some(root.children()[i].child.clone())
  }
}

/// Depth-first iterator over references to every value in a forest of subtrees,
/// in key order. Shared by the public `descendants` iterators and [`ExactValueIter`].
pub(crate) struct ValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  stack: Vec<&'a Node<P, C, V, A>, A>,
  max_remaining: usize,
}

impl<P, C, V, A> Clone for ValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      stack: self.stack.clone(),
      max_remaining: self.max_remaining,
    }
  }
}

impl<'a, P, C, V, A> ValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      stack: Vec::new_in(alloc),
      max_remaining: 0,
    }
  }

  #[inline]
  pub(crate) const fn from_stack(
    stack: Vec<&'a Node<P, C, V, A>, A>,
    max_remaining: usize,
  ) -> Self {
    Self {
      stack,
      max_remaining,
    }
  }
}

impl<'a, P, C, V, A> Iterator for ValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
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

  fn size_hint(&self) -> (usize, Option<usize>) {
    if self.stack.is_empty() {
      return (0, Some(0));
    }
    // Every non-empty node on the stack has disjoint child subtrees, each
    // holding at least one value; an empty root contributes (0, exact=true).
    let mut lower = 0usize;
    let mut exact = true;
    for &node in &self.stack {
      let own = usize::from(node.value.is_some());
      let children = node.children().len();
      lower += own + children;
      if children > 0 {
        exact = false;
      }
    }
    if exact {
      (lower, Some(lower))
    } else {
      (lower, Some(self.max_remaining.max(lower)))
    }
  }

  #[inline]
  fn fold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    while let Some(node) = self.stack.pop() {
      for edge in node.children().iter().rev() {
        self.stack.push(&edge.child);
      }
      if let Some(v) = node.value.as_ref() {
        accum = f(accum, v);
      }
    }
    accum
  }
}

impl<P, C, V, A> FusedIterator for ValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
}

/// Exact-size, double-ended iterator over references to every value in a trie.
///
/// The reverse stack is seeded lazily on the first `next_back()` or `rfold()`
/// call; `remaining` stops front and back from ever crossing or overlapping.
pub(crate) struct ExactValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  front: ValueIter<'a, P, C, V, A>,
  back: RevValueIter<'a, P, C, V, A>,
  back_root: Option<&'a Node<P, C, V, A>>,
  remaining: usize,
}

impl<P, C, V, A> Clone for ExactValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    if self.remaining == 0 {
      return Self::empty(self.front.stack.allocator().clone());
    }
    Self {
      front: self.front.clone(),
      back: self.back.clone(),
      back_root: self.back_root,
      remaining: self.remaining,
    }
  }
}

impl<'a, P, C, V, A> ExactValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      front: ValueIter::empty(alloc.clone()),
      back: RevValueIter::empty(alloc),
      back_root: None,
      remaining: 0,
    }
  }

  #[inline]
  fn new(root: &'a Node<P, C, V, A>, len: usize) -> Self {
    Self {
      front: root.value_iter(len),
      back: RevValueIter::empty(root.allocator().clone()),
      back_root: Some(root),
      remaining: len,
    }
  }
}

impl<'a, P, C, V, A> Iterator for ExactValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    if self.remaining == 0 {
      return None;
    }
    let v = self.front.next()?;
    self.remaining -= 1;
    Some(v)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    (self.remaining, Some(self.remaining))
  }

  #[inline]
  fn count(self) -> usize {
    self.remaining
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }

  #[inline]
  fn fold<B, F>(self, accum: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    if self.remaining == 0 {
      return accum;
    }
    // Forward-only fast path: `next_back` was never called, so every remaining
    // item in `front` is unyielded and needs no counter decrement in the loop.
    if self.back_root.is_some() {
      return self.front.fold(accum, f);
    }
    self.fold_bounded(accum, f)
  }
}

impl<'a, P, C, V, A> ExactValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[cold]
  #[inline(never)]
  fn fold_bounded<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, &'a V) -> B,
  {
    let mut rem = self.remaining;
    while rem > 0 {
      let Some(node) = self.front.stack.pop() else {
        break;
      };
      for edge in node.children().iter().rev() {
        self.front.stack.push(&edge.child);
      }
      if let Some(v) = node.value.as_ref() {
        rem -= 1;
        accum = f(accum, v);
      }
    }
    accum
  }
}

impl<P, C, V, A> DoubleEndedIterator for ExactValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    if self.remaining == 0 {
      return None;
    }
    if let Some(root) = self.back_root.take() {
      self.back.stack.push(RevFrame::Node(root));
    }
    let v = self.back.next()?;
    self.remaining -= 1;
    Some(v)
  }

  fn rfold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    let mut rem = self.remaining;
    if rem == 0 {
      return accum;
    }
    if let Some(root) = self.back_root.take() {
      self.back.stack.push(RevFrame::Node(root));
    }
    while rem > 0 {
      let Some(frame) = self.back.stack.pop() else {
        break;
      };
      match frame {
        RevFrame::Node(node) => {
          if let Some(v) = node.value.as_ref() {
            self.back.stack.push(RevFrame::Value(v));
          }
          for edge in node.children() {
            self.back.stack.push(RevFrame::Node(&edge.child));
          }
        }
        RevFrame::Value(v) => {
          rem -= 1;
          accum = f(accum, v);
        }
      }
    }
    accum
  }
}

impl<P, C, V, A> ExactSizeIterator for ExactValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  fn len(&self) -> usize {
    self.remaining
  }
}

impl<P, C, V, A> FusedIterator for ExactValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
}

/// Iterator over a pre-collected list of value references (the ancestor chain).
pub(crate) struct SliceIter<'a, V, A: Allocator> {
  values: Vec<&'a V, A>,
  front: usize,
  back: usize,
}

impl<V, A: Allocator + Clone> Clone for SliceIter<'_, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    let slice = self.as_slice();
    let mut values = Vec::with_capacity_in(slice.len(), self.values.allocator().clone());
    values.extend_from_slice(slice);
    Self::new(values)
  }
}

impl<'a, V, A: Allocator> SliceIter<'a, V, A> {
  #[inline]
  pub(crate) fn new(values: Vec<&'a V, A>) -> Self {
    let back = values.len();
    Self {
      values,
      front: 0,
      back,
    }
  }

  #[inline]
  pub(crate) fn as_slice(&self) -> &[&'a V] {
    &self.values[self.front..self.back]
  }
}

impl<'a, V, A: Allocator> Iterator for SliceIter<'a, V, A> {
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    if self.front == self.back {
      return None;
    }
    let v = self.values[self.front];
    self.front += 1;
    Some(v)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    let len = self.back - self.front;
    (len, Some(len))
  }

  #[inline]
  fn count(self) -> usize {
    self.back - self.front
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }

  #[inline]
  fn nth(&mut self, n: usize) -> Option<Self::Item> {
    let rem = self.back - self.front;
    if n >= rem {
      self.front = self.back;
      return None;
    }
    self.front += n;
    let v = self.values[self.front];
    self.front += 1;
    Some(v)
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.values[self.front..self.back]
      .iter()
      .copied()
      .fold(init, f)
  }
}

impl<V, A: Allocator> DoubleEndedIterator for SliceIter<'_, V, A> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    if self.front == self.back {
      return None;
    }
    self.back -= 1;
    Some(self.values[self.back])
  }

  #[inline]
  fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
    let rem = self.back - self.front;
    if n >= rem {
      self.back = self.front;
      return None;
    }
    self.back -= n + 1;
    Some(self.values[self.back])
  }

  #[inline]
  fn rfold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    self.values[self.front..self.back]
      .iter()
      .copied()
      .rfold(init, f)
  }
}

impl<V, A: Allocator> ExactSizeIterator for SliceIter<'_, V, A> {
  #[inline]
  fn len(&self) -> usize {
    self.back - self.front
  }
}

impl<V, A: Allocator> FusedIterator for SliceIter<'_, V, A> {}

/// After a child edge has been mutated, restore canonical (path-compressed)
/// shape at index `i` of `node`: prune an emptied child, or collapse a
/// valueless single-child child by extending the edge label.
fn normalize_child<P: Counter, C, V, A: Allocator>(node: &mut Node<P, C, V, A>, i: usize) {
  if node.children()[i].child.value.is_some() {
    return;
  }
  match node.children()[i].child.children().len() {
    0 => {
      // Dead end: drop the edge entirely.
      node.remove_child_edge(i);
    }
    1 => {
      // The mutation made this child unique. Reserve before detaching its
      // only edge so the rest of the merge needs only moves.
      let edge = &mut node.children[i];
      let tail_len = edge.child.children[0].label.len();
      edge.label.reserve(tail_len);
      let child = edge
        .child
        .get_mut()
        .expect("normalized child is uniquely owned");
      let grandchild = child.children.pop().expect("checked exactly one child");
      edge.label.append_moved(grandchild.label);
      // The first component stays the same, so the packed index still matches.
      edge.child = grandchild.child;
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

/// Reserve the full path once, using the allocator carried by the parent key.
fn key_with_label<C: Clone, A: Allocator + Clone>(prefix: &Vec<C, A>, label: &[C]) -> Vec<C, A> {
  let len = prefix
    .len()
    .checked_add(label.len())
    .expect("key length overflow");
  let mut key = Vec::with_capacity_in(len, prefix.allocator().clone());
  key.extend_from_slice(prefix);
  key.extend_from_slice(label);
  key
}

/// A frame in [`RevValueIter`]'s explicit DFS stack: either a subtree still to be
/// expanded, or a value ready to be yielded once its descendants are exhausted.
enum RevFrame<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  Node(&'a Node<P, C, V, A>),
  Value(&'a V),
}

impl<P: Counter, C, V, A: Allocator> Copy for RevFrame<'_, P, C, V, A> {}

impl<P: Counter, C, V, A: Allocator> Clone for RevFrame<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

/// Depth-first iterator over references to every value in a forest of subtrees, in
/// *reverse* key order (mirror of [`ValueIter`]). A node's own value sorts before
/// all its descendants, so descending order visits the larger children first and
/// the node's own value last.
pub(crate) struct RevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  stack: Vec<RevFrame<'a, P, C, V, A>, A>,
  max_remaining: usize,
}

impl<P, C, V, A> Clone for RevValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    Self {
      stack: self.stack.clone(),
      max_remaining: self.max_remaining,
    }
  }
}

impl<'a, P, C, V, A> RevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      stack: Vec::new_in(alloc),
      max_remaining: 0,
    }
  }

  /// Seeds the stack from a forest of subtree roots given in *ascending* key
  /// order; iteration then yields them in descending order (the last/largest root
  /// is processed first).
  #[inline]
  fn from_nodes(nodes: Vec<&'a Node<P, C, V, A>, A>, max_remaining: usize) -> Self
  where
    A: Clone,
  {
    Self {
      stack: collect_in(
        nodes.iter().copied().map(RevFrame::Node),
        nodes.allocator().clone(),
      ),
      max_remaining,
    }
  }
}

impl<'a, P, C, V, A> Iterator for RevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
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

  fn size_hint(&self) -> (usize, Option<usize>) {
    if self.stack.is_empty() {
      return (0, Some(0));
    }
    let mut lower = 0usize;
    let mut exact = true;
    for frame in &self.stack {
      match frame {
        RevFrame::Value(_) => lower += 1,
        RevFrame::Node(node) => {
          let own = usize::from(node.value.is_some());
          let children = node.children().len();
          lower += own + children;
          if children > 0 {
            exact = false;
          }
        }
      }
    }
    if exact {
      (lower, Some(lower))
    } else {
      (lower, Some(self.max_remaining.max(lower)))
    }
  }

  fn fold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    while let Some(frame) = self.stack.pop() {
      match frame {
        RevFrame::Node(node) => {
          if let Some(v) = node.value.as_ref() {
            self.stack.push(RevFrame::Value(v));
          }
          for edge in node.children() {
            self.stack.push(RevFrame::Node(&edge.child));
          }
        }
        RevFrame::Value(v) => accum = f(accum, v),
      }
    }
    accum
  }
}

impl<P, C, V, A> FusedIterator for RevValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
}

/// Exact-size reverse iterator over references to every value in a trie.
pub(crate) struct ExactRevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  inner: RevValueIter<'a, P, C, V, A>,
  remaining: usize,
}

impl<P, C, V, A> Clone for ExactRevValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    if self.remaining == 0 {
      return Self::empty(self.inner.stack.allocator().clone());
    }
    Self {
      inner: self.inner.clone(),
      remaining: self.remaining,
    }
  }
}

impl<'a, P, C, V, A> ExactRevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      inner: RevValueIter::empty(alloc),
      remaining: 0,
    }
  }

  #[inline]
  fn new(root: &'a Node<P, C, V, A>, len: usize) -> Self
  where
    A: Clone,
  {
    Self {
      inner: root.rev_value_iter(len),
      remaining: len,
    }
  }
}

impl<'a, P, C, V, A> Iterator for ExactRevValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  type Item = &'a V;

  #[inline]
  fn next(&mut self) -> Option<Self::Item> {
    if self.remaining == 0 {
      return None;
    }
    let v = self.inner.next()?;
    self.remaining -= 1;
    Some(v)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    (self.remaining, Some(self.remaining))
  }

  #[inline]
  fn count(self) -> usize {
    self.remaining
  }

  #[inline]
  fn fold<B, F>(self, init: B, f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    if self.remaining == 0 {
      return init;
    }
    self.inner.fold(init, f)
  }
}

impl<P, C, V, A> ExactSizeIterator for ExactRevValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  fn len(&self) -> usize {
    self.remaining
  }
}

impl<P, C, V, A> FusedIterator for ExactRevValueIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
}

/// A frame in [`RangeIter`]'s and [`RevRangeIter`]'s explicit DFS stacks. Each
/// frame carries the reconstructed key prefix from the root, so a yielded
/// entry's full key is built without a second traversal.
enum RangeFrame<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  Node {
    node: &'a Node<P, C, V, A>,
    key: Vec<C, A>,
  },
  Yield {
    key: Vec<C, A>,
    value: &'a V,
  },
}

impl<P, C, V, A> Clone for RangeFrame<'_, P, C, V, A>
where
  C: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    match self {
      Self::Node { node, key } => Self::Node {
        node,
        key: key.clone(),
      },
      Self::Yield { key, value } => Self::Yield {
        key: key.clone(),
        value,
      },
    }
  }
}

#[inline]
fn within_upper<C: Ord, A: Allocator>(key: &[C], upper: &Bound<Vec<C, A>>) -> bool {
  match upper {
    Bound::Unbounded => true,
    Bound::Included(ub) => key.cmp(ub.as_slice()) != Ordering::Greater,
    Bound::Excluded(ub) => key.cmp(ub.as_slice()) == Ordering::Less,
  }
}

#[inline]
fn within_lower<C: Ord, A: Allocator>(key: &[C], lower: &Bound<Vec<C, A>>) -> bool {
  match lower {
    Bound::Unbounded => true,
    Bound::Included(lb) => key.cmp(lb.as_slice()) != Ordering::Less,
    Bound::Excluded(lb) => key.cmp(lb.as_slice()) == Ordering::Greater,
  }
}

/// Appends the in-range portion of `frame` onto `back` in ascending key order
/// (smallest deepest, largest on top), preserving the invariant that every frame
/// in `back` satisfies `upper`.
fn push_frame_to_back<'a, P, C, V, A>(
  back: &mut Vec<RangeFrame<'a, P, C, V, A>, A>,
  upper: &Bound<Vec<C, A>>,
  frame: RangeFrame<'a, P, C, V, A>,
) where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  match frame {
    RangeFrame::Yield { key, value } => {
      if within_upper(&key, upper) {
        back.push(RangeFrame::Yield { key, value });
      }
    }
    RangeFrame::Node { node, key } => {
      let (ub, included) = match upper {
        Bound::Unbounded => {
          back.push(RangeFrame::Node { node, key });
          return;
        }
        Bound::Included(ub) => (ub.as_slice(), true),
        Bound::Excluded(ub) => (ub.as_slice(), false),
      };
      let shared = common_len(&key, ub);
      if shared < key.len() {
        if shared < ub.len() && key[shared] < ub[shared] {
          back.push(RangeFrame::Node { node, key });
        }
        return;
      }
      seed_upper(back, node, key, &ub[shared..], included);
    }
  }
}

/// Double-ended cursor over `(key, value)` entries within a range or prefix,
/// ascending from the front and descending from the back.
///
/// Invariant: `front` holds frames strictly descending from index 0 to the top,
/// `back` (lazily allocated on the first reverse call) holds frames strictly
/// ascending from index 0 to the top that already satisfy `upper`, and every
/// key in `front` is strictly smaller than every key in `back`.
pub(crate) struct RangeIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  front: Vec<RangeFrame<'a, P, C, V, A>, A>,
  upper: Bound<Vec<C, A>>,
  done: bool,
  back: Option<Vec<RangeFrame<'a, P, C, V, A>, A>>,
  max_remaining: usize,
}

impl<P, C, V, A> Clone for RangeIter<'_, P, C, V, A>
where
  C: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    if self.done {
      return Self::empty(self.front.allocator().clone());
    }
    Self {
      front: self.front.clone(),
      upper: self.upper.clone(),
      done: false,
      back: self.back.clone(),
      max_remaining: self.max_remaining,
    }
  }
}

impl<P, C, V, A> RangeIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      front: Vec::new_in(alloc),
      upper: Bound::Unbounded,
      done: true,
      back: None,
      max_remaining: 0,
    }
  }
}

impl<'a, P, C, V, A> Iterator for RangeIter<'a, P, C, V, A>
where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  type Item = (Vec<C, A>, &'a V);

  fn next(&mut self) -> Option<Self::Item> {
    if self.done {
      return None;
    }
    loop {
      while let Some(frame) = self.front.pop() {
        match frame {
          RangeFrame::Node { node, key } => {
            // Push children in reverse so the smallest is visited first (ascending),
            // then the node's own value on top so it precedes its descendants.
            for edge in node.children().iter().rev() {
              let child_key = key_with_label(&key, &edge.label);
              self.front.push(RangeFrame::Node {
                node: &edge.child,
                key: child_key,
              });
            }
            if let Some(value) = node.value.as_ref() {
              self.front.push(RangeFrame::Yield { key, value });
            }
          }
          RangeFrame::Yield { key, value } => {
            // Entries arrive in ascending order, so the first key past the upper
            // bound ends iteration: nothing remaining can be within range.
            if within_upper(&key, &self.upper) {
              return Some((key, value));
            }
            self.done = true;
            self.front.clear();
            if let Some(back) = self.back.as_mut() {
              back.clear();
            }
            return None;
          }
        }
      }
      let Some(back) = self.back.as_mut().filter(|b| !b.is_empty()) else {
        self.done = true;
        return None;
      };
      // Split the smallest half of `back` into `front` in reverse order for
      // amortized O(1) rebalancing under alternating front/back calls.
      let mid = back.len().div_ceil(2);
      let keep = back.len() - mid;
      back.rotate_left(mid);
      self.front.reserve(mid);
      while back.len() > keep {
        if let Some(frame) = back.pop() {
          self.front.push(frame);
        }
      }
    }
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    if self.done {
      return (0, Some(0));
    }
    let mut lower = 0usize;
    let mut exact = true;

    // Scan `front` from top (smallest) to bottom (largest), stopping as soon as
    // a frame reaches or exceeds `upper`.
    for frame in self.front.iter().rev() {
      match frame {
        RangeFrame::Yield { key, .. } => {
          if within_upper(key, &self.upper) {
            lower += 1;
          } else {
            break;
          }
        }
        RangeFrame::Node { node, key } => {
          let own = usize::from(node.value.is_some());
          let children = node.children().len();
          match &self.upper {
            Bound::Unbounded => {
              lower += own + children;
              if children > 0 {
                exact = false;
              }
            }
            Bound::Included(ub) | Bound::Excluded(ub) => {
              let included = matches!(self.upper, Bound::Included(_));
              let ub = ub.as_slice();
              let shared = common_len(key, ub);
              if shared < key.len() {
                if shared < ub.len() && key[shared] < ub[shared] {
                  lower += own + children;
                  if children > 0 {
                    exact = false;
                  }
                } else {
                  break;
                }
              } else if key.len() == ub.len() {
                if included && own == 1 {
                  lower += 1;
                }
                break;
              } else {
                // `key` is a strict prefix of `ub`: `node.value` is `< ub`,
                // children may straddle `ub`, and all deeper frames are `> ub`.
                lower += own;
                if children > 0 {
                  exact = false;
                }
                break;
              }
            }
          }
        }
      }
    }

    // Every frame in `back` already satisfies `upper`.
    if let Some(back) = &self.back {
      for frame in back {
        match frame {
          RangeFrame::Yield { .. } => lower += 1,
          RangeFrame::Node { node, .. } => {
            let own = usize::from(node.value.is_some());
            let children = node.children().len();
            lower += own + children;
            if children > 0 {
              exact = false;
            }
          }
        }
      }
    }

    if exact {
      (lower, Some(lower))
    } else {
      (lower, Some(self.max_remaining.max(lower)))
    }
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }

  fn fold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    if self.done {
      return accum;
    }
    loop {
      while let Some(frame) = self.front.pop() {
        match frame {
          RangeFrame::Node { node, key } => {
            for edge in node.children().iter().rev() {
              let child_key = key_with_label(&key, &edge.label);
              self.front.push(RangeFrame::Node {
                node: &edge.child,
                key: child_key,
              });
            }
            if let Some(value) = node.value.as_ref() {
              self.front.push(RangeFrame::Yield { key, value });
            }
          }
          RangeFrame::Yield { key, value } => {
            if within_upper(&key, &self.upper) {
              accum = f(accum, (key, value));
            } else {
              return accum;
            }
          }
        }
      }
      let Some(back) = self.back.as_mut() else {
        return accum;
      };
      if back.is_empty() {
        return accum;
      }
      self.front.reserve(back.len());
      while let Some(frame) = back.pop() {
        self.front.push(frame);
      }
    }
  }
}

impl<P, C, V, A> DoubleEndedIterator for RangeIter<'_, P, C, V, A>
where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  fn next_back(&mut self) -> Option<Self::Item> {
    if self.done {
      return None;
    }
    let back = self
      .back
      .get_or_insert_with(|| Vec::new_in(self.front.allocator().clone()));
    loop {
      while let Some(frame) = back.pop() {
        match frame {
          RangeFrame::Node { node, key } => {
            if let Some(value) = node.value.as_ref() {
              back.push(RangeFrame::Yield {
                key: key.clone(),
                value,
              });
            }
            for edge in node.children().iter() {
              let child_key = key_with_label(&key, &edge.label);
              back.push(RangeFrame::Node {
                node: &edge.child,
                key: child_key,
              });
            }
          }
          RangeFrame::Yield { key, value } => return Some((key, value)),
        }
      }
      if self.front.is_empty() {
        self.done = true;
        return None;
      }
      // Split the largest half of `front` into `back` in ascending order,
      // filtering against `upper`, for amortized O(1) rebalancing.
      let mid = self.front.len().div_ceil(2);
      let keep = self.front.len() - mid;
      self.front.rotate_left(mid);
      while self.front.len() > keep {
        if let Some(frame) = self.front.pop() {
          push_frame_to_back(back, &self.upper, frame);
        }
      }
    }
  }

  fn rfold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    if self.done {
      return accum;
    }
    let mut back = self
      .back
      .take()
      .unwrap_or_else(|| Vec::new_in(self.front.allocator().clone()));
    loop {
      while let Some(frame) = back.pop() {
        match frame {
          RangeFrame::Node { node, key } => {
            if let Some(value) = node.value.as_ref() {
              back.push(RangeFrame::Yield {
                key: key.clone(),
                value,
              });
            }
            for edge in node.children().iter() {
              let child_key = key_with_label(&key, &edge.label);
              back.push(RangeFrame::Node {
                node: &edge.child,
                key: child_key,
              });
            }
          }
          RangeFrame::Yield { key, value } => accum = f(accum, (key, value)),
        }
      }
      if self.front.is_empty() {
        return accum;
      }
      while let Some(frame) = self.front.pop() {
        push_frame_to_back(&mut back, &self.upper, frame);
      }
    }
  }
}

impl<P, C, V, A> FusedIterator for RangeIter<'_, P, C, V, A>
where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
}

/// Seeds `stack` (for ascending iteration) with exactly the entries of `node`'s
/// subtree whose full key is `>= lower` (`included`) or `> lower` (otherwise),
/// where `lower == key ++ suffix`. `key` is the already-reconstructed prefix from
/// the root to `node`.
///
/// The frames are pushed so the normal ascending expansion yields them in order:
/// the matching child's seeded frames sit above (are popped before) the wholly
/// greater right siblings.
fn seed_lower<'a, P, C, V, A>(
  stack: &mut Vec<RangeFrame<'a, P, C, V, A>, A>,
  mut node: &'a Node<P, C, V, A>,
  mut key: Vec<C, A>,
  mut suffix: &[C],
  included: bool,
) where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  loop {
    let Some(first) = suffix.first() else {
      // `lower` is exactly this node's key. Its descendants all outrank it, so they
      // are included wholesale; the node's own value is included only when the bound
      // is inclusive.
      if included {
        stack.push(RangeFrame::Node { node, key });
      } else {
        for edge in node.children().iter().rev() {
          let child_key = key_with_label(&key, &edge.label);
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
      let child_key = key_with_label(&key, &edge.label);
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key: child_key,
      });
    }
    // Children whose first component is below `first` are wholly below the bound and
    // excluded. The matching child (if any) is seeded last, so its frames sit on top.
    let Ok(i) = idx else {
      return;
    };
    let edge = &node.children()[i];
    let shared = common_len::<C>(&edge.label, suffix);
    if shared == edge.label.len() {
      // Whole edge matched: extend `key` in place and continue descending.
      key.extend_from_slice(&edge.label);
      node = &edge.child;
      suffix = &suffix[shared..];
      continue;
    }
    if shared == suffix.len() || suffix[shared] < edge.label[shared] {
      // The bound ends mid-edge or diverges below it. Include the entire subtree.
      key.extend_from_slice(&edge.label);
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key,
      });
    }
    // Otherwise the edge diverges below `lower`: the whole subtree is excluded.
    return;
  }
}

/// Seeds `stack` (for DESCENDING iteration) with exactly the entries of `node`'s
/// subtree whose full key is `<= upper` (`included`) or `< upper` (otherwise),
/// where `upper == key ++ suffix`. The mirror of [`seed_lower`]: frames are pushed
/// so the descending expansion yields them in order — the matching child's seeded
/// frames sit above (are popped before) the wholly-smaller left siblings, which sit
/// above the node's own value.
fn seed_upper<'a, P, C, V, A>(
  stack: &mut Vec<RangeFrame<'a, P, C, V, A>, A>,
  mut node: &'a Node<P, C, V, A>,
  mut key: Vec<C, A>,
  mut suffix: &[C],
  included: bool,
) where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  loop {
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
        key: key.clone(),
        value,
      });
    }
    let idx = node.child_index(first);
    let (Ok(lt_end) | Err(lt_end)) = idx;
    // Children whose first component is below `first` are wholly below the bound and
    // sort before the matching child's subtree; push them next (ascending, so the
    // largest lands higher and is popped first).
    for edge in node.children()[..lt_end].iter() {
      let child_key = key_with_label(&key, &edge.label);
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key: child_key,
      });
    }
    // The matching child (if any) holds the keys nearest `upper`; seed it last so its
    // frames sit on top and are popped first. Children whose first component exceeds
    // `first` are wholly above the bound and excluded.
    let Ok(i) = idx else {
      return;
    };
    let edge = &node.children()[i];
    let shared = common_len::<C>(&edge.label, suffix);
    if shared == edge.label.len() {
      // Whole edge matched: extend `key` in place and continue descending.
      key.extend_from_slice(&edge.label);
      node = &edge.child;
      suffix = &suffix[shared..];
      continue;
    }
    if shared < suffix.len() && suffix[shared] > edge.label[shared] {
      // The edge diverges below `upper`: the whole subtree is below it — include it.
      key.extend_from_slice(&edge.label);
      stack.push(RangeFrame::Node {
        node: &edge.child,
        key,
      });
    }
    // Otherwise the edge diverges above `upper`: the whole subtree is excluded.
    return;
  }
}

/// Reverse cursor over `(key, value)` entries within a range, in DESCENDING key
/// order (the mirror of [`RangeIter`]). Borrows the shared node graph (`&V`, no
/// value clones); each yielded key is reconstructed by concatenating the
/// root-to-node edge labels.
pub(crate) struct RevRangeIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  stack: Vec<RangeFrame<'a, P, C, V, A>, A>,
  lower: Bound<Vec<C, A>>,
  done: bool,
  max_remaining: usize,
}

impl<P, C, V, A> Clone for RevRangeIter<'_, P, C, V, A>
where
  C: Clone,
  P: Counter,
  A: Allocator + Clone,
{
  #[inline]
  fn clone(&self) -> Self {
    if self.done {
      return Self::empty(self.stack.allocator().clone());
    }
    Self {
      stack: self.stack.clone(),
      lower: self.lower.clone(),
      done: false,
      max_remaining: self.max_remaining,
    }
  }
}

impl<P, C, V, A> RevRangeIter<'_, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  #[inline]
  pub(crate) fn empty(alloc: A) -> Self {
    Self {
      stack: Vec::new_in(alloc),
      lower: Bound::Unbounded,
      done: true,
      max_remaining: 0,
    }
  }
}

impl<'a, P, C, V, A> Iterator for RevRangeIter<'a, P, C, V, A>
where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
  type Item = (Vec<C, A>, &'a V);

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
              key: key.clone(),
              value,
            });
          }
          for edge in node.children().iter() {
            let child_key = key_with_label(&key, &edge.label);
            self.stack.push(RangeFrame::Node {
              node: &edge.child,
              key: child_key,
            });
          }
        }
        RangeFrame::Yield { key, value } => {
          // Entries arrive in descending order, so the first key below the lower
          // bound ends iteration: nothing remaining can be within range.
          if within_lower(&key, &self.lower) {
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

  fn size_hint(&self) -> (usize, Option<usize>) {
    if self.done {
      return (0, Some(0));
    }
    let mut lower = 0usize;
    let mut exact = true;

    // Scan `stack` from top (largest) to bottom (smallest), stopping as soon as
    // a frame reaches or falls below `self.lower`.
    for frame in self.stack.iter().rev() {
      match frame {
        RangeFrame::Yield { key, .. } => {
          if within_lower(key, &self.lower) {
            lower += 1;
          } else {
            break;
          }
        }
        RangeFrame::Node { node, key } => {
          let own = usize::from(node.value.is_some());
          let children = node.children().len();
          match &self.lower {
            Bound::Unbounded => {
              lower += own + children;
              if children > 0 {
                exact = false;
              }
            }
            Bound::Included(lb) | Bound::Excluded(lb) => {
              let included = matches!(self.lower, Bound::Included(_));
              let lb = lb.as_slice();
              let shared = common_len(key, lb);
              if shared < key.len() {
                if shared == lb.len() || key[shared] > lb[shared] {
                  lower += own + children;
                  if children > 0 {
                    exact = false;
                  }
                } else {
                  break;
                }
              } else if key.len() == lb.len() {
                // `key == lb`: all children strictly exceed `lb`; `node.value`
                // matches iff inclusive; deeper frames are strictly `< lb`.
                lower += usize::from(included && own == 1) + children;
                if children > 0 {
                  exact = false;
                }
                break;
              } else {
                // `key` is a strict prefix of `lb`: `node.value` is `< lb`,
                // children may straddle `lb`, and all deeper frames are `< lb`.
                if children > 0 {
                  exact = false;
                }
                break;
              }
            }
          }
        }
      }
    }

    if exact {
      (lower, Some(lower))
    } else {
      (lower, Some(self.max_remaining.max(lower)))
    }
  }

  fn fold<B, F>(mut self, mut accum: B, mut f: F) -> B
  where
    F: FnMut(B, Self::Item) -> B,
  {
    if self.done {
      return accum;
    }
    while let Some(frame) = self.stack.pop() {
      match frame {
        RangeFrame::Node { node, key } => {
          if let Some(value) = node.value.as_ref() {
            self.stack.push(RangeFrame::Yield {
              key: key.clone(),
              value,
            });
          }
          for edge in node.children().iter() {
            let child_key = key_with_label(&key, &edge.label);
            self.stack.push(RangeFrame::Node {
              node: &edge.child,
              key: child_key,
            });
          }
        }
        RangeFrame::Yield { key, value } => {
          if within_lower(&key, &self.lower) {
            accum = f(accum, (key, value));
          } else {
            return accum;
          }
        }
      }
    }
    accum
  }
}

impl<P, C, V, A> FusedIterator for RevRangeIter<'_, P, C, V, A>
where
  C: Ord + Clone,
  P: Counter,
  A: Allocator + Clone,
{
}
