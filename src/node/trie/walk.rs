//! A key on its way down a trie.

use core::{alloc::Allocator, cmp::Ordering, iter::Peekable};

use super::super::{
  block::{Edge, Label, Node, Target},
  bytes,
  count::Counter,
  room::NoRoom,
};
use crate::{Component, RadixKey, SharedAllocator};

/// What is left of a key.
pub(crate) trait Walk<C: Component> {
  /// The edge of `node` that begins with the next component, or the index that such an
  /// edge would have. `None` if the key ends here.
  fn search<P: Counter, V, A: Allocator>(
    &mut self,
    node: Node<'_, P, C, V, A>,
  ) -> Option<Result<usize, usize>>;

  /// Goes along the edge that the search has found, as far as the key takes the same
  /// way. Gives back the number of components.
  ///
  /// The first one has matched in the search and is not compared once more. So it is 1 at
  /// least, whatever a comparison would say the next time.
  fn follow<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, C, V, A>) -> usize;

  /// Whether the whole label of `edge` matches what is left of the key, advancing past
  /// it on a match. On a mismatch, the walk position is unspecified.
  #[inline]
  fn matches<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, C, V, A>) -> bool {
    self.follow(edge) == edge.label_len()
  }

  /// Whether the key ends here.
  fn is_done(&mut self) -> bool;

  /// Whether the next component comes before this one. There must be one.
  fn is_before(&mut self, other: &C) -> bool;

  /// All that is left.
  fn rest<A: SharedAllocator>(&mut self, alloc: &A) -> Result<Label<C, A>, NoRoom>;
}

/// A key whose components lie side by side.
pub(crate) struct SliceWalk<'k, C> {
  key: &'k [C],
  at: usize,
}

impl<'k, C: Component> SliceWalk<'k, C> {
  #[inline]
  pub(crate) fn new(key: &'k [C]) -> Self {
    Self { key, at: 0 }
  }

  #[inline]
  fn left(&self) -> &'k [C] {
    &self.key[self.at..]
  }
}

impl<C: Component> Walk<C> for SliceWalk<'_, C> {
  #[inline]
  fn search<P: Counter, V, A: Allocator>(
    &mut self,
    node: Node<'_, P, C, V, A>,
  ) -> Option<Result<usize, usize>> {
    let first = self.key.get(self.at)?;
    Some(node.search_owned(first))
  }

  #[inline]
  fn follow<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, C, V, A>) -> usize {
    let (label, left) = (edge.label(), self.left());
    let most = label.len().min(left.len());
    let matched = if let Some(word) = edge.word() {
      // What lies behind the end of the label or of the key does not count.
      bytes::common(word, bytes::word(self.key, self.at)).min(most)
    } else if let Some(matched) = bytes::common_len(label, left) {
      matched
    } else if label[1..most] == left[1..most] {
      most
    } else {
      let mut both = label[1..most].iter().zip(&left[1..most]);
      1 + both.position(|(a, b)| a != b).unwrap_or(most - 1)
    };
    self.at += matched;
    matched
  }

  #[inline]
  fn matches<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, C, V, A>) -> bool {
    let len = edge.label_len();
    let left = self.left();
    if left.len() < len {
      return false;
    }
    let ok = if let Some(word) = edge.word() {
      bytes::common(word, bytes::word(self.key, self.at)) >= len
    } else {
      match_long(edge.label(), &left[..len])
    };
    if ok {
      self.at += len;
    }
    ok
  }

  #[inline]
  fn is_done(&mut self) -> bool {
    self.at == self.key.len()
  }

  #[inline]
  fn is_before(&mut self, other: &C) -> bool {
    self.key[self.at].order(other).is_lt()
  }

  #[inline]
  fn rest<A: SharedAllocator>(&mut self, alloc: &A) -> Result<Label<C, A>, NoRoom> {
    Label::copy_of(self.left(), alloc.clone())
  }
}

/// Compares an out-of-line or non-byte edge label against an equal-length key prefix.
#[cold]
#[inline(never)]
fn match_long<C: Component>(label: &[C], prefix: &[C]) -> bool {
  if let Some(same) = bytes::same_bytes(label, prefix) {
    same
  } else {
    label[1..] == prefix[1..]
  }
}

/// A key whose components come one by one.
pub(crate) struct IterWalk<'k, K: RadixKey + ?Sized + 'k>(Peekable<K::Iter<'k>>);

impl<'k, K: RadixKey + ?Sized> IterWalk<'k, K> {
  #[inline]
  pub(crate) fn new(key: &'k K) -> Self {
    Self(key.components().peekable())
  }
}

impl<K: RadixKey + ?Sized> Walk<K::Owned> for IterWalk<'_, K> {
  #[inline]
  fn search<P: Counter, V, A: Allocator>(
    &mut self,
    node: Node<'_, P, K::Owned, V, A>,
  ) -> Option<Result<usize, usize>> {
    let first = self.0.peek()?;
    Some(node.search::<K>(first.clone()))
  }

  fn follow<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, K::Owned, V, A>) -> usize {
    self.0.next();
    let mut matched = 1;
    for stored in &edge.label()[1..] {
      match self.0.peek() {
        Some(walked) if K::compare(stored, walked.clone()) == Ordering::Equal => {
          matched += 1;
          self.0.next();
        }
        _ => break,
      }
    }
    matched
  }

  #[inline]
  fn is_done(&mut self) -> bool {
    self.0.peek().is_none()
  }

  #[inline]
  fn is_before(&mut self, other: &K::Owned) -> bool {
    let next = self.0.peek();
    next.is_some_and(|next| K::compare(other, next.clone()).is_gt())
  }

  fn rest<A: SharedAllocator>(&mut self, alloc: &A) -> Result<Label<K::Owned, A>, NoRoom> {
    Label::collect(self.0.by_ref().map(K::to_owned), alloc.clone())
  }
}

/// Where a key leads from a node.
pub(super) enum Step {
  /// It ends here.
  End,
  /// It takes this edge to its end, and goes on from the node below or ends there.
  Down(usize),
  /// It ends at the value in this edge.
  Leaf(usize),
  /// It leaves the trie.
  Off(Off),
}

/// Where a key leaves the trie.
#[derive(Clone, Copy)]
pub(super) enum Off {
  /// No edge begins with its next component. One that does belongs at this index.
  New(usize),
  /// It goes on behind the value in this edge.
  Below(usize),
  /// It ends inside this edge, after so many components of the label.
  Inside(usize, usize),
  /// It takes another way inside this edge, after so many components of the label.
  Split(usize, usize),
}

/// Takes one step from `node`.
#[inline]
pub(super) fn find<C: Component, P: Counter, V, A: Allocator>(
  node: Node<'_, P, C, V, A>,
  key: &mut impl Walk<C>,
) -> Step {
  let i = match key.search(node) {
    Some(Ok(i)) => i,
    Some(Err(at)) => return Step::Off(Off::New(at)),
    None => return Step::End,
  };
  let edge = &node.edges()[i];
  let matched = key.follow(edge);
  if matched == edge.label().len() {
    match edge.target() {
      Target::Node(_) => Step::Down(i),
      Target::Value(_) if key.is_done() => Step::Leaf(i),
      Target::Value(_) => Step::Off(Off::Below(i)),
    }
  } else if key.is_done() {
    Step::Off(Off::Inside(i, matched))
  } else {
    Step::Off(Off::Split(i, matched))
  }
}

/// A key in one form or the other, where two keys must have the same type.
pub(crate) enum AnyWalk<'k, K: RadixKey + ?Sized> {
  Slice(SliceWalk<'k, K::Owned>),
  Iter(IterWalk<'k, K>),
}

impl<'k, K: RadixKey + ?Sized> AnyWalk<'k, K> {
  pub(crate) fn new(key: &'k K) -> Self {
    match key.as_owned() {
      Some(components) => Self::Slice(SliceWalk::new(components)),
      None => Self::Iter(IterWalk::new(key)),
    }
  }
}

macro_rules! either {
  ($walk:expr, $key:ident => $call:expr) => {
    match $walk {
      AnyWalk::Slice($key) => $call,
      AnyWalk::Iter($key) => $call,
    }
  };
}

impl<K: RadixKey + ?Sized> Walk<K::Owned> for AnyWalk<'_, K> {
  fn search<P: Counter, V, A: Allocator>(
    &mut self,
    node: Node<'_, P, K::Owned, V, A>,
  ) -> Option<Result<usize, usize>> {
    either!(self, key => key.search(node))
  }

  fn follow<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, K::Owned, V, A>) -> usize {
    either!(self, key => key.follow(edge))
  }

  fn matches<P: Counter, V, A: Allocator>(&mut self, edge: &Edge<P, K::Owned, V, A>) -> bool {
    either!(self, key => key.matches(edge))
  }

  fn is_done(&mut self) -> bool {
    either!(self, key => key.is_done())
  }

  fn is_before(&mut self, other: &K::Owned) -> bool {
    either!(self, key => key.is_before(other))
  }

  fn rest<A: SharedAllocator>(&mut self, alloc: &A) -> Result<Label<K::Owned, A>, NoRoom> {
    either!(self, key => key.rest(alloc))
  }
}
