//! The trie: safe code over the functions of a node. The reads and the cursors are
//! here, the edits in `mutate.rs`, and one step down in `walk.rs`.

use core::{alloc::Allocator, cmp::Ordering, fmt, iter::FusedIterator, ops::Bound};
use std::vec::Vec;

use super::{
  block::{Edge, Link, Node, Target},
  count::Counter,
  room::{NoRoom, reserve},
};
use crate::{RadixKey, SharedAllocator};

mod mutate;
mod walk;

use walk::{Off, Step, find};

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

/// Subtree root and reconstructed prefix key returned by [`Node::prefix_anchor`].
struct PrefixAnchor<'a, P: Counter, C, V, A: Allocator> {
  top: Target<'a, P, C, V, A>,
  key: Vec<C, A>,
  include_self: bool,
}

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
  fn push(&mut self, item: T) -> Result<(), NoRoom> {
    if let Some(slot) = self.first.get_mut(self.len) {
      *slot = Some(item);
      self.len += 1;
    } else {
      reserve(&mut self.rest, 1)?;
      self.rest.push(item);
    }
    Ok(())
  }

  #[inline]
  fn pop(&mut self) -> Option<T> {
    self.rest.pop().or_else(|| {
      self.len = self.len.checked_sub(1)?;
      self.first[self.len].take()
    })
  }
}

impl<'a, P: Counter, C, V, A: Allocator> Node<'a, P, C, V, A> {
  /// Calls `each` with every value below this node, in the order of the keys.
  ///
  /// The depth of the trie does not matter: what is still to be visited waits in a
  /// stack that allocates only when more than 16 levels have edges left.
  fn values_below(self, mut each: impl FnMut(&'a V)) -> Result<(), NoRoom> {
    let mut edges = self.edges().iter();
    let mut waiting = SmallStack::<_, 16, _>::new_in(self.allocator());
    loop {
      let Some(edge) = edges.next() else {
        match waiting.pop() {
          Some(above) => edges = above,
          None => return Ok(()),
        }
        continue;
      };
      let target = edge.target();
      if let Some(value) = target.value() {
        each(value);
      }
      if let Target::Node(child) = target
        && child.len() > 0
      {
        let above = core::mem::replace(&mut edges, child.edges().iter());
        // Nothing to come back for behind a last edge, so a chain needs no stack.
        if !above.as_slice().is_empty() {
          waiting.push(above)?;
        }
      }
    }
  }

  /// Iterates references to every value in this subtree, in key order.
  #[inline]
  fn value_iter(self, max_remaining: usize) -> ValueIter<'a, P, C, V, A>
  where
    A: Clone,
  {
    ValueIter::from_stack(
      collect_in([Target::Node(self)], self.allocator().clone()),
      max_remaining,
    )
  }

  /// Iterates references to every value in this subtree, in reverse key order.
  #[inline]
  fn rev_value_iter(self, max_remaining: usize) -> RevValueIter<'a, P, C, V, A>
  where
    A: Clone,
  {
    RevValueIter::from_nodes(
      collect_in([Target::Node(self)], self.allocator().clone()),
      max_remaining,
    )
  }

  /// The number of values here and below.
  #[cfg(any(test, fuzzing))]
  pub(crate) fn count(self) -> usize {
    let mut count = usize::from(self.value().is_some());
    self.values_below(|_| count += 1).unwrap();
    count
  }

  /// Checks the canonical (path-compressed) invariants for a subtree rooted here:
  /// no edge label is empty, the index is right, and every non-root node without a
  /// value has two edges or more. A node with a plain value has one at least. `is_root`
  /// exempts the root, which is never merged.
  #[cfg(any(test, fuzzing))]
  pub(crate) fn is_canonical(self, is_root: bool) -> bool
  where
    C: PartialEq,
  {
    let mut nodes = std::vec![(self, is_root)];
    while let Some((node, is_root)) = nodes.pop() {
      let least = match node.value() {
        None => 2,
        Some(_) => usize::from(super::bytes::is_plain::<V>()),
      };
      if !is_root && node.len() < least {
        return false;
      }
      if !node.index_is_right() {
        return false;
      }
      for edge in node.edges() {
        if edge.label().is_empty() {
          return false;
        }
        if let Target::Node(child) = edge.target() {
          nodes.push((child, false));
        }
      }
    }
    true
  }
}

impl<'a, P, C, V, A> Node<'a, P, C, V, A>
where
  C: Ord,
  P: Counter,
  A: Allocator,
{
  /// Returns a reference to the value stored at exactly the components yielded by
  /// `key`, if any. Zero allocation: `key` is walked lazily.
  fn get<'k, K, I>(self, mut key: I) -> Option<&'a V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    while let Some(first) = key.next() {
      let i = node.search::<K>(first).ok()?;
      let edge = &node.edges()[i];
      // The child search already matched the first component.
      let (_, rest) = edge.label().split_first()?;
      for c in rest {
        let item = key.next()?;
        if K::compare(c, item) != Ordering::Equal {
          return None;
        }
      }
      match edge.target() {
        Target::Node(child) => node = child,
        Target::Value(value) => return key.next().is_none().then_some(value),
      }
    }
    node.value()
  }

  /// Returns the value of the deepest stored key that is a prefix of `key`. When
  /// `inclusive`, an exact match counts as its own ancestor.
  fn ancestor<'k, K, I>(self, key: I, inclusive: bool) -> Option<&'a V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    let mut deepest = None;
    loop {
      if inclusive || key.peek().is_some() {
        deepest = node.value().or(deepest);
      }
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        // A value that the key goes on behind belongs to a shorter key.
        Step::Off(Off::Below(i)) => return node.edges()[i].target().value(),
        Step::Leaf(i) if inclusive => return node.edges()[i].target().value(),
        Step::End | Step::Leaf(_) | Step::Off(_) => return deepest,
      }
    }
  }

  /// The edges covering all strict descendants.
  fn descendant_edges<'k, K, I>(self, key: I) -> &'a [Edge<P, C, V, A>]
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        Step::End => return node.edges(),
        // The prefix ends mid-edge, so what the edge leads to is a strict descendant.
        Step::Off(Off::Inside(i, _)) => return &node.edges()[i..=i],
        Step::Leaf(_) | Step::Off(_) => return &[],
      }
    }
  }
}

impl<'a, P: Counter, C: Ord, V, A: Allocator + Clone> Node<'a, P, C, V, A> {
  /// Collects references to the values of every stored key that is a prefix of
  /// `key`, inclusive of an exact match, in root-to-`key` order.
  fn ancestors<'k, K, I>(self, key: I) -> Vec<&'a V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut found = Vec::new_in(self.allocator().clone());
    let mut node = self;
    let mut key = key.peekable();
    loop {
      if let Some(v) = node.value() {
        found.push(v);
      }
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        Step::Leaf(i) | Step::Off(Off::Below(i)) => {
          found.extend(node.edges()[i].target().value());
          return found;
        }
        Step::End | Step::Off(_) => return found,
      }
    }
  }

  /// Collects `(key, value)` for every stored key that is a prefix of `key`,
  /// inclusive of an exact match, in root-to-`key` (ascending) order — the
  /// key-carrying form of [`ancestors`](Self::ancestors).
  fn ancestor_entries<'k, K, I>(self, key: I) -> PathEntries<'a, C, V, A>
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
      if let Some(v) = node.value() {
        found.push((acc.clone(), v));
      }
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => {
          acc.extend_from_slice(node.edges()[i].label());
          node = node.child(i);
        }
        Step::Leaf(i) | Step::Off(Off::Below(i)) => {
          let edge = &node.edges()[i];
          if let Some(value) = edge.target().value() {
            acc.extend_from_slice(edge.label());
            found.push((acc, value));
          }
          return found;
        }
        Step::End | Step::Off(_) => return found,
      }
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// key order.
  #[inline]
  fn descendant_iter<'k, K, I>(self, key: I, max_remaining: usize) -> ValueIter<'a, P, C, V, A>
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
  fn descendant_roots<'k, K, I>(self, key: I) -> Vec<Target<'a, P, C, V, A>, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let edges = self.descendant_edges::<K, _>(key);
    collect_in(edges.iter().map(Edge::target), self.allocator().clone())
  }

  /// Returns the smallest key in this subtree (component lexicographic order) and
  /// its value. A node's own value precedes all its descendants, so the minimum is
  /// found by taking each node's value if present, else descending into its
  /// smallest (first) child.
  fn minimum(self) -> Option<(Vec<C, A>, &'a V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C, A> = Vec::new_in(self.allocator().clone());
    loop {
      if let Some(v) = node.value() {
        return Some((key, v));
      }
      let edge = node.edges().first()?;
      key.extend_from_slice(edge.label());
      match edge.target() {
        Target::Node(child) => node = child,
        Target::Value(value) => return Some((key, value)),
      }
    }
  }

  /// Returns the largest key in this subtree (component lexicographic order) and
  /// its value. Every descendant outranks a node's own value, so the maximum lives
  /// in the largest (last) child whenever one exists, and is a node's own value
  /// only at a childless leaf.
  fn maximum(self) -> Option<(Vec<C, A>, &'a V)>
  where
    C: Clone,
  {
    let mut node = self;
    let mut key: Vec<C, A> = Vec::new_in(self.allocator().clone());
    loop {
      match node.edges().last() {
        Some(edge) => {
          key.extend_from_slice(edge.label());
          match edge.target() {
            Target::Node(child) => node = child,
            Target::Value(value) => return Some((key, value)),
          }
        }
        None => return node.value().map(|v| (key, v)),
      }
    }
  }

  /// Iterates references to the values of every *strict* descendant of `key`, in
  /// reverse key order.
  #[inline]
  fn descendant_rev_iter<'k, K, I>(
    self,
    key: I,
    max_remaining: usize,
  ) -> RevValueIter<'a, P, C, V, A>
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
    self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
    max_remaining: usize,
  ) -> RangeIter<'a, P, C, V, A>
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
    self,
    lower: Bound<Vec<C, A>>,
    upper: Bound<Vec<C, A>>,
    max_remaining: usize,
  ) -> RevRangeIter<'a, P, C, V, A>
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

  /// Descends to the place below which are exactly the keys having `key` as a prefix
  /// (inclusive of the key itself): the one reached when `key` is fully consumed at the
  /// end of an edge, or the end of the edge when `key` ends mid-edge. `None` if no key
  /// has `key` as a prefix.
  fn prefix_top<'k, K, I>(self, key: I) -> Option<Target<'a, P, C, V, A>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        Step::End => return Some(Target::Node(node)),
        // `key` ends mid-edge: all that the edge leads to carries the prefix.
        Step::Leaf(i) | Step::Off(Off::Inside(i, _)) => return Some(node.edges()[i].target()),
        Step::Off(_) => return None,
      }
    }
  }

  /// Iterates references to the values of every descendant of `key` **including the
  /// value at `key` itself**, in key order (the node-inclusive mirror of
  /// [`descendant_iter`](Self::descendant_iter)).
  #[inline]
  fn descendant_iter_inclusive<'k, K, I>(
    self,
    key: I,
    max_remaining: usize,
  ) -> ValueIter<'a, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let Some(top) = self.prefix_top::<K, _>(key) else {
      return ValueIter::empty(self.allocator().clone());
    };
    ValueIter::from_stack(collect_in([top], self.allocator().clone()), max_remaining)
  }

  /// Descends to the subtree root covering entries with `key` as a prefix.
  /// Returns `None` if no stored key has `key` as a prefix.
  fn prefix_anchor<'k, K, I>(self, key: I, inclusive: bool) -> Option<PrefixAnchor<'a, P, C, V, A>>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let mut node = self;
    let mut acc: Vec<C, A> = Vec::new_in(self.allocator().clone());
    let mut key = key.peekable();
    loop {
      match find::<K, _, _, _, _>(node, &mut key) {
        Step::Down(i) => {
          acc.extend_from_slice(node.edges()[i].label());
          node = node.child(i);
        }
        Step::End => {
          if !inclusive && node.len() == 0 {
            return None;
          }
          return Some(PrefixAnchor {
            top: Target::Node(node),
            key: acc,
            include_self: inclusive,
          });
        }
        Step::Leaf(_) if !inclusive => return None,
        Step::Leaf(i) | Step::Off(Off::Inside(i, _)) => {
          // If `key` ends mid-edge, all that the edge leads to carries the prefix with a
          // key that strictly extends `key`, so inclusive and strict agree here.
          let edge = &node.edges()[i];
          acc.extend_from_slice(edge.label());
          return Some(PrefixAnchor {
            top: edge.target(),
            key: acc,
            include_self: true,
          });
        }
        Step::Off(_) => return None,
      }
    }
  }

  /// Forward `(key, value)` cursor over the entries having `key` as a prefix
  /// (node-`inclusive`, or strict), in ascending key order.
  fn prefix_range_iter<'k, K, I>(
    self,
    key: I,
    inclusive: bool,
    max_remaining: usize,
  ) -> RangeIter<'a, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let Some(anchor) = self.prefix_anchor::<K, _>(key, inclusive) else {
      return RangeIter::empty(self.allocator().clone());
    };
    let front = match anchor.top {
      // `RangeIter` pops from the top, so push children largest-first for ascending output.
      Target::Node(node) if !anchor.include_self => collect_in(
        node
          .edges()
          .iter()
          .rev()
          .map(|edge| RangeFrame::new(edge.target(), key_with_label(&anchor.key, edge.label()))),
        self.allocator().clone(),
      ),
      top => collect_in([RangeFrame::new(top, anchor.key)], self.allocator().clone()),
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
    self,
    key: I,
    inclusive: bool,
    max_remaining: usize,
  ) -> RevRangeIter<'a, P, C, V, A>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
    C: Clone,
  {
    let Some(anchor) = self.prefix_anchor::<K, _>(key, inclusive) else {
      return RevRangeIter::empty(self.allocator().clone());
    };
    let stack = match anchor.top {
      // `RevRangeIter` pops from the top, so push children smallest-first for descending
      // output.
      Target::Node(node) if !anchor.include_self => collect_in(
        node
          .edges()
          .iter()
          .map(|edge| RangeFrame::new(edge.target(), key_with_label(&anchor.key, edge.label()))),
        self.allocator().clone(),
      ),
      top => collect_in([RangeFrame::new(top, anchor.key)], self.allocator().clone()),
    };
    RevRangeIter {
      stack,
      lower: Bound::Unbounded,
      done: false,
      max_remaining,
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
  // `None` exactly if there are no entries. So `new` can be `const`, and an emptied
  // trie is the same as a new one.
  root: Option<Link<P, C, V, A>>,
  len: usize,
  alloc: A,
}

// O(1) clone — no `V: Clone` (the pointer is bumped, values are not touched).
impl<P, C, V, A> Clone for Root<P, C, V, A>
where
  P: Counter,
  A: SharedAllocator,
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
  pub(crate) const fn new_in(alloc: A) -> Self
  where
    A: SharedAllocator,
  {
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

  #[inline]
  fn top(&self) -> Option<Node<'_, P, C, V, A>> {
    self.root.as_ref().map(Link::node)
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
    self.top()?.get::<K, _>(key)
  }

  /// Returns the value of the deepest stored prefix of `key`; `inclusive` decides
  /// whether an exact match is its own ancestor.
  #[inline]
  pub(crate) fn ancestor<'k, K, I>(&self, key: I, inclusive: bool) -> Option<&V>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    self.top()?.ancestor::<K, _>(key, inclusive)
  }
}

impl<P: Counter, C: Ord, V, A: Allocator + Clone> Root<P, C, V, A> {
  /// Iterates references to every value in the trie, in key order.
  #[inline]
  pub(crate) fn values(&self) -> ExactValueIter<'_, P, C, V, A> {
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    self.top()?.minimum()
  }

  /// Returns the largest key (component lexicographic order) and its value.
  #[inline]
  pub(crate) fn maximum(&self) -> Option<(Vec<C, A>, &V)>
  where
    C: Clone,
  {
    self.top()?.maximum()
  }

  /// Iterates references to every value in the trie, in reverse key order.
  #[inline]
  pub(crate) fn values_rev(&self) -> ExactRevValueIter<'_, P, C, V, A> {
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    match self.top() {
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
    match self.top() {
      Some(root) => root.ancestor_entries::<K, _>(key),
      None => Vec::new_in(self.alloc.clone()),
    }
  }
}

#[cfg(any(test, fuzzing))]
#[cfg_attr(fuzzing, allow(dead_code, reason = "the fuzzer needs only some of it"))]
impl<P, C, V, A> Root<P, C, V, A>
where
  C: Ord,
  P: Counter,
  A: Allocator,
{
  /// Test-only: a trie over this node.
  pub(crate) fn over(root: Link<P, C, V, A>, alloc: A) -> Self {
    let len = root.node().count();
    let root = Some(root);
    Self { root, len, alloc }
  }

  /// Test-only: the link to the top node. There is one exactly if there are entries.
  pub(crate) fn link(&self) -> Option<&Link<P, C, V, A>> {
    self.root.as_ref()
  }

  /// Test-only: number of direct edges from the root.
  pub(crate) fn root_child_count(&self) -> usize {
    self.top().map_or(0, Node::len)
  }

  /// Test-only: whether the root holds a value.
  pub(crate) fn root_has_value(&self) -> bool {
    self.top().is_some_and(|r| r.value().is_some())
  }

  /// Test-only: the true value count by walking the trie, to cross-check the
  /// incrementally-tracked `len`.
  pub(crate) fn count_values(&self) -> usize {
    self.top().map_or(0, Node::count)
  }

  /// Test-only: whether the trie is in canonical path-compressed form.
  pub(crate) fn is_canonical(&self) -> bool {
    self.top().is_none_or(|r| r.is_canonical(true))
  }

  /// Test-only: the child subtree pointer for the root edge starting with
  /// component `first`, for structural-sharing (`ptr_eq`) assertions. The edge must not
  /// lead to a plain value.
  pub(crate) fn edge_child(&self, first: &C) -> Option<Link<P, C, V, A>> {
    let root = self.top()?;
    let i = root.search_owned(first).ok()?;
    root.edges()[i].child().cloned()
  }
}

/// Depth-first iterator over references to every value in a forest of subtrees,
/// in key order. Shared by the public `descendants` iterators and [`ExactValueIter`].
/// A subtree can be a single value in an edge.
pub(crate) struct ValueIter<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  stack: Vec<Target<'a, P, C, V, A>, A>,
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
    stack: Vec<Target<'a, P, C, V, A>, A>,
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
    while let Some(target) = self.stack.pop() {
      if let Target::Node(node) = target {
        // push children in reverse so the smallest is visited first (key order)
        self
          .stack
          .extend(node.edges().iter().rev().map(Edge::target));
      }
      if let Some(v) = target.value() {
        return Some(v);
      }
    }
    None
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    if self.stack.is_empty() {
      return (0, Some(0));
    }
    // Every target on the stack has disjoint child subtrees, each holding at least
    // one value; an empty root contributes (0, exact=true).
    let mut lower = 0usize;
    let mut exact = true;
    for target in &self.stack {
      let own = usize::from(target.value().is_some());
      let children = target.len();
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
    while let Some(target) = self.stack.pop() {
      if let Target::Node(node) = target {
        self
          .stack
          .extend(node.edges().iter().rev().map(Edge::target));
      }
      if let Some(v) = target.value() {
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
  back_root: Option<Node<'a, P, C, V, A>>,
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
  fn new(root: Node<'a, P, C, V, A>, len: usize) -> Self {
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
      let Some(target) = self.front.stack.pop() else {
        break;
      };
      if let Target::Node(node) = target {
        let targets = node.edges().iter().rev().map(Edge::target);
        self.front.stack.extend(targets);
      }
      if let Some(v) = target.value() {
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
          if let Some(v) = node.value() {
            self.back.stack.push(RevFrame::Value(v));
          }
          for edge in node.edges() {
            self.back.stack.push(edge.target().into());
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
  Node(Node<'a, P, C, V, A>),
  Value(&'a V),
}

impl<'a, P: Counter, C, V, A: Allocator> From<Target<'a, P, C, V, A>> for RevFrame<'a, P, C, V, A> {
  #[inline]
  fn from(target: Target<'a, P, C, V, A>) -> Self {
    match target {
      Target::Node(node) => Self::Node(node),
      Target::Value(value) => Self::Value(value),
    }
  }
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
  fn from_nodes(nodes: Vec<Target<'a, P, C, V, A>, A>, max_remaining: usize) -> Self
  where
    A: Clone,
  {
    Self {
      stack: collect_in(
        nodes.iter().copied().map(RevFrame::from),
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
          if let Some(v) = node.value() {
            self.stack.push(RevFrame::Value(v));
          }
          for edge in node.edges() {
            self.stack.push(edge.target().into());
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
          let own = usize::from(node.value().is_some());
          let children = node.edges().len();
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
          if let Some(v) = node.value() {
            self.stack.push(RevFrame::Value(v));
          }
          for edge in node.edges() {
            self.stack.push(edge.target().into());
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
  fn new(root: Node<'a, P, C, V, A>, len: usize) -> Self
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
    node: Node<'a, P, C, V, A>,
    key: Vec<C, A>,
  },
  Yield {
    key: Vec<C, A>,
    value: &'a V,
  },
}

impl<'a, P: Counter, C, V, A: Allocator> RangeFrame<'a, P, C, V, A> {
  #[inline]
  fn new(target: Target<'a, P, C, V, A>, key: Vec<C, A>) -> Self {
    match target {
      Target::Node(node) => Self::Node { node, key },
      Target::Value(value) => Self::Yield { key, value },
    }
  }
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
        node: *node,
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

  #[inline]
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
            for edge in node.edges().iter().rev() {
              let child_key = key_with_label(&key, edge.label());
              self.front.push(RangeFrame::new(edge.target(), child_key));
            }
            if let Some(value) = node.value() {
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
          let own = usize::from(node.value().is_some());
          let children = node.edges().len();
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
            let own = usize::from(node.value().is_some());
            let children = node.edges().len();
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
            for edge in node.edges().iter().rev() {
              let child_key = key_with_label(&key, edge.label());
              self.front.push(RangeFrame::new(edge.target(), child_key));
            }
            if let Some(value) = node.value() {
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
            if let Some(value) = node.value() {
              back.push(RangeFrame::Yield {
                key: key.clone(),
                value,
              });
            }
            for edge in node.edges().iter() {
              let child_key = key_with_label(&key, edge.label());
              back.push(RangeFrame::new(edge.target(), child_key));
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
            if let Some(value) = node.value() {
              back.push(RangeFrame::Yield {
                key: key.clone(),
                value,
              });
            }
            for edge in node.edges().iter() {
              let child_key = key_with_label(&key, edge.label());
              back.push(RangeFrame::new(edge.target(), child_key));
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
  mut node: Node<'a, P, C, V, A>,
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
        for edge in node.edges().iter().rev() {
          let child_key = key_with_label(&key, edge.label());
          stack.push(RangeFrame::new(edge.target(), child_key));
        }
      }
      return;
    };

    // `lower` extends strictly below this node, so the node's own value (a proper
    // prefix of `lower`) is below the bound and excluded. Children fall into three
    // groups by their first component relative to `first`. `first` is a stored owned
    // component (from the materialized bound), so this is a stored-vs-stored search.
    let idx = node.search_owned(first);
    let gt_start = match idx {
      Ok(i) => i + 1,
      Err(i) => i,
    };
    // Children whose first component exceeds `first` are wholly above the bound, and
    // sort after the matching child's subtree — push them first (deepest), reversed
    // so the smallest of them is popped first.
    for edge in node.edges()[gt_start..].iter().rev() {
      let child_key = key_with_label(&key, edge.label());
      stack.push(RangeFrame::new(edge.target(), child_key));
    }
    // Children whose first component is below `first` are wholly below the bound and
    // excluded. The matching child (if any) is seeded last, so its frames sit on top.
    let Ok(i) = idx else {
      return;
    };
    let edge = &node.edges()[i];
    let shared = common_len::<C>(edge.label(), suffix);
    if shared == edge.label().len() {
      // Whole edge matched: extend `key` in place and continue descending.
      key.extend_from_slice(edge.label());
      suffix = &suffix[shared..];
      match edge.target() {
        Target::Node(child) => node = child,
        Target::Value(value) => {
          // It is the bound itself, or it lies before it.
          if included && suffix.is_empty() {
            stack.push(RangeFrame::Yield { key, value });
          }
          return;
        }
      }
      continue;
    }
    if shared == suffix.len() || suffix[shared] < edge.label()[shared] {
      // The bound ends mid-edge or diverges below it. Include the entire subtree.
      key.extend_from_slice(edge.label());
      stack.push(RangeFrame::new(edge.target(), key));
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
  mut node: Node<'a, P, C, V, A>,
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
      if included && let Some(value) = node.value() {
        stack.push(RangeFrame::Yield { key, value });
      }
      return;
    };

    // `upper` extends strictly below this node, so the node's own value (a proper
    // prefix of `upper`) is below the bound and INCLUDED. It is the smallest key in
    // this local group, so push it first (deepest, yielded last).
    if let Some(value) = node.value() {
      stack.push(RangeFrame::Yield {
        key: key.clone(),
        value,
      });
    }
    let idx = node.search_owned(first);
    let (Ok(lt_end) | Err(lt_end)) = idx;
    // Children whose first component is below `first` are wholly below the bound and
    // sort before the matching child's subtree; push them next (ascending, so the
    // largest lands higher and is popped first).
    for edge in node.edges()[..lt_end].iter() {
      let child_key = key_with_label(&key, edge.label());
      stack.push(RangeFrame::new(edge.target(), child_key));
    }
    // The matching child (if any) holds the keys nearest `upper`; seed it last so its
    // frames sit on top and are popped first. Children whose first component exceeds
    // `first` are wholly above the bound and excluded.
    let Ok(i) = idx else {
      return;
    };
    let edge = &node.edges()[i];
    let shared = common_len::<C>(edge.label(), suffix);
    if shared == edge.label().len() {
      // Whole edge matched: extend `key` in place and continue descending.
      key.extend_from_slice(edge.label());
      suffix = &suffix[shared..];
      match edge.target() {
        Target::Node(child) => node = child,
        Target::Value(value) => {
          // It is the bound itself, or it lies before it.
          if included || !suffix.is_empty() {
            stack.push(RangeFrame::Yield { key, value });
          }
          return;
        }
      }
      continue;
    }
    if shared < suffix.len() && suffix[shared] > edge.label()[shared] {
      // The edge diverges below `upper`: the whole subtree is below it — include it.
      key.extend_from_slice(edge.label());
      stack.push(RangeFrame::new(edge.target(), key));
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
          if let Some(value) = node.value() {
            self.stack.push(RangeFrame::Yield {
              key: key.clone(),
              value,
            });
          }
          for edge in node.edges().iter() {
            let child_key = key_with_label(&key, edge.label());
            self.stack.push(RangeFrame::new(edge.target(), child_key));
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
          let own = usize::from(node.value().is_some());
          let children = node.edges().len();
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
          if let Some(value) = node.value() {
            self.stack.push(RangeFrame::Yield {
              key: key.clone(),
              value,
            });
          }
          for edge in node.edges().iter() {
            let child_key = key_with_label(&key, edge.label());
            self.stack.push(RangeFrame::new(edge.target(), child_key));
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
