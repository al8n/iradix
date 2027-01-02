//! The trie: safe code over the functions of a node. The reads are here, the cursors in
//! `cursor.rs`, the edits in `mutate.rs`, what two versions have in common in
//! `versions.rs`, and one step down in `walk.rs`.

use core::alloc::Allocator;
use std::vec::Vec;

use super::{
  block::{Link, Node, Target},
  count::Counter,
  room::{NoRoom, reserve},
};
use crate::{Component, SharedAllocator};

mod cursor;
mod mutate;
mod versions;
mod walk;

pub(crate) use cursor::Cursor;
pub(crate) use walk::{AnyWalk, IterWalk, SliceWalk, Walk};
use walk::{Off, Step, find};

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

  /// The number of values here and below.
  #[cfg(any(test, fuzzing))]
  pub(crate) fn count(self) -> usize {
    let mut count = usize::from(self.value().is_some());
    self.values_below(|_| count += 1).unwrap();
    count
  }

  /// Checks the canonical (path-compressed) invariants for a subtree rooted here:
  /// no edge label is empty, each lies where it should, the index is right, and every
  /// non-root node without a value has two edges or more. A node with a plain value has one
  /// at least. `is_root` exempts the root, which is never merged.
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
        if edge.label().is_empty() || !edge.label_is_in_place() {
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
  C: Component,
  P: Counter,
  A: Allocator,
{
  /// Returns a reference to the value stored at exactly the components yielded by
  /// `key`, if any. Zero allocation: `key` is walked lazily.
  fn get(self, mut key: impl Walk<C>) -> Option<&'a V> {
    let mut node = self;
    while let Some(found) = key.search(node) {
      let edge = &node.edges()[found.ok()?];
      if key.follow(edge) < edge.label_len() {
        return None;
      }
      match edge.target() {
        Target::Node(child) => node = child,
        Target::Value(value) => return key.is_done().then_some(value),
      }
    }
    node.value()
  }

  /// Returns the value of the deepest stored key that is a prefix of `key`. When
  /// `inclusive`, an exact match counts as its own ancestor.
  fn ancestor(self, mut key: impl Walk<C>, inclusive: bool) -> Option<&'a V> {
    let mut node = self;
    let mut deepest = None;
    loop {
      if inclusive || !key.is_done() {
        deepest = node.value().or(deepest);
      }
      match find(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        // A value that the key goes on behind belongs to a shorter key.
        Step::Off(Off::Below(i)) => return node.edges()[i].target().value(),
        Step::Leaf(i) if inclusive => return node.edges()[i].target().value(),
        Step::End | Step::Leaf(_) | Step::Off(_) => return deepest,
      }
    }
  }

  /// Collects references to the values of every stored key that is a prefix of
  /// `key`, inclusive of an exact match, in root-to-`key` order.
  fn ancestors(self, mut key: impl Walk<C>) -> Vec<&'a V> {
    let mut found = Vec::new();
    let mut node = self;
    loop {
      found.extend(node.value());
      match find(node, &mut key) {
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
  fn ancestor_entries(self, mut key: impl Walk<C>) -> Vec<(C::Key, &'a V)> {
    let mut found = Vec::new();
    let mut parts = Vec::new();
    let mut node = self;
    loop {
      if let Some(value) = node.value() {
        found.push((C::to_key(&parts), value));
      }
      match find(node, &mut key) {
        Step::Down(i) => {
          parts.extend_from_slice(node.edges()[i].label());
          node = node.child(i);
        }
        Step::Leaf(i) | Step::Off(Off::Below(i)) => {
          let edge = &node.edges()[i];
          if let Some(value) = edge.target().value() {
            parts.extend_from_slice(edge.label());
            found.push((C::into_key(parts), value));
          }
          return found;
        }
        Step::End | Step::Off(_) => return found,
      }
    }
  }

  /// The smallest key and its value. A node's own value comes before all that is below
  /// it.
  fn minimum(self) -> Option<(C::Key, &'a V)> {
    let mut parts = Vec::new();
    let mut target = Target::Node(self);
    loop {
      if let Some(value) = target.value() {
        return Some((C::into_key(parts), value));
      }
      let Target::Node(node) = target else {
        return None;
      };
      let edge = node.edges().first()?;
      parts.extend_from_slice(edge.label());
      target = edge.target();
    }
  }

  /// The largest key and its value. All that is below a node comes after its own value.
  fn maximum(self) -> Option<(C::Key, &'a V)> {
    let mut parts = Vec::new();
    let mut target = Target::Node(self);
    while let Target::Node(node) = target
      && let Some(edge) = node.edges().last()
    {
      parts.extend_from_slice(edge.label());
      target = edge.target();
    }
    Some((C::into_key(parts), target.value()?))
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
  C: Component,
  P: Counter,
  A: Allocator,
{
  /// Returns a reference to the value stored at exactly `key`, if any.
  #[inline]
  pub(crate) fn get(&self, key: impl Walk<C>) -> Option<&V> {
    self.top()?.get(key)
  }

  /// Returns the value of the deepest stored prefix of `key`; `inclusive` decides
  /// whether an exact match is its own ancestor.
  #[inline]
  pub(crate) fn ancestor(&self, key: impl Walk<C>, inclusive: bool) -> Option<&V> {
    self.top()?.ancestor(key, inclusive)
  }
}

impl<P: Counter, C: Component, V, A: Allocator> Root<P, C, V, A> {
  /// The values of all keys that are a prefix of `key`, or `key` itself, from the
  /// shortest one on.
  pub(crate) fn ancestors(&self, key: impl Walk<C>) -> Vec<&V> {
    self.top().map_or_else(Vec::new, |top| top.ancestors(key))
  }

  /// [`ancestors`](Self::ancestors) with their keys.
  pub(crate) fn ancestor_entries(&self, key: impl Walk<C>) -> Vec<(C::Key, &V)> {
    let top = self.top();
    top.map_or_else(Vec::new, |top| top.ancestor_entries(key))
  }

  /// The value of the first entry.
  pub(crate) fn first_value(&self) -> Option<&V> {
    cursor::first(Target::Node(self.top()?))
  }

  /// The value of the last entry.
  pub(crate) fn last_value(&self) -> Option<&V> {
    cursor::last(Target::Node(self.top()?))
  }

  /// The first entry.
  pub(crate) fn minimum(&self) -> Option<(C::Key, &V)> {
    self.top()?.minimum()
  }

  /// The last entry.
  pub(crate) fn maximum(&self) -> Option<(C::Key, &V)> {
    self.top()?.maximum()
  }
}

#[cfg(any(test, fuzzing))]
#[cfg_attr(fuzzing, allow(dead_code, reason = "the fuzzer needs only some of it"))]
impl<P, C, V, A> Root<P, C, V, A>
where
  C: Component,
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
