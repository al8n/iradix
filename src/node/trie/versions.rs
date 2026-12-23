//! What two versions of a trie have in common.
//!
//! Versions share nodes, and a node never changes while two of them have it. So the very
//! same node at a key means the same entries there and below. A plain value lies in an
//! edge and has no node: there the bits are compared, and what is left of the label that
//! leads to it.

use core::{alloc::Allocator, cmp::Ordering};

use super::{
  super::{
    block::{Edge, Node, Target},
    bytes::same_bits,
    count::Counter,
  },
  Root,
  walk::{Off, Step, Walk, find},
};
use crate::Component;

/// What an edge leads to, behind what is left of its label.
type Way<'a, P, C, V, A> = (&'a [C], Target<'a, P, C, V, A>);

#[inline]
fn along<P: Counter, C, V, A: Allocator>(edge: &Edge<P, C, V, A>) -> Way<'_, P, C, V, A> {
  (edge.label(), edge.target())
}

#[inline]
fn at<P: Counter, C, V, A: Allocator>(node: Node<'_, P, C, V, A>) -> Way<'_, P, C, V, A> {
  (&[], Target::Node(node))
}

/// What lies at a key and below. It is `None` if there is nothing.
pub(crate) struct Place<'a, P: Counter, C, V, A: Allocator>(Option<Way<'a, P, C, V, A>>);

impl<P: Counter, C, V, A: Allocator> Clone for Place<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Place<'_, P, C, V, A> {}

impl<P: Counter, C: Component, V, A: Allocator> Place<'_, P, C, V, A> {
  /// Whether it is the same node or the same plain value, or nothing in both. No value
  /// that has a node is looked at.
  pub(crate) fn is_same(self, other: Self) -> bool {
    match (self.0, other.0) {
      (None, None) => true,
      (Some((_, Target::Node(a))), Some((_, Target::Node(b)))) => a.ptr_eq(b),
      (Some((x, Target::Value(a))), Some((y, Target::Value(b)))) => same_bits(a, b) && x == y,
      _ => false,
    }
  }

  /// What lies at `label` from here.
  fn behind(self, mut label: &[C]) -> Self {
    let Some((mut rest, mut target)) = self.0 else {
      return self;
    };
    loop {
      let both = rest.len().min(label.len());
      if rest[..both] != label[..both] {
        return Self(None);
      }
      (rest, label) = (&rest[both..], &label[both..]);
      let Some(first) = label.first() else {
        return Self(Some((rest, target)));
      };
      let Target::Node(node) = target else {
        return Self(None);
      };
      let Ok(i) = node.search_owned(first) else {
        return Self(None);
      };
      (rest, target) = along(&node.edges()[i]);
    }
  }
}

/// Goes through the edges of two nodes side by side. Calls `each` for every first
/// component at which they do not lead to the same.
fn each_difference<'a, P: Counter, C: Component, V, A: Allocator>(
  mut old: &'a [Edge<P, C, V, A>],
  mut new: &'a [Edge<P, C, V, A>],
  mut each: impl FnMut(&C, Place<'a, P, C, V, A>, Place<'a, P, C, V, A>),
) {
  loop {
    let (x, y) = (old.first(), new.first());
    let order = match (x, y) {
      (Some(x), Some(y)) if Place(Some(along(x))).is_same(Place(Some(along(y)))) => {
        (old, new) = (&old[1..], &new[1..]);
        continue;
      }
      (Some(x), Some(y)) => x.label()[0].order(&y.label()[0]),
      (Some(_), None) => Ordering::Less,
      (None, Some(_)) => Ordering::Greater,
      (None, None) => return,
    };
    let x = x.filter(|_| order.is_le());
    let y = y.filter(|_| order.is_ge());
    old = &old[usize::from(x.is_some())..];
    new = &new[usize::from(y.is_some())..];
    if let Some(edge) = x.or(y) {
      each(&edge.label()[0], Place(x.map(along)), Place(y.map(along)));
    }
  }
}

impl<P: Counter, C: Component, V, A: Allocator> Root<P, C, V, A> {
  /// Whether both have the very same nodes. Two empty tries have.
  pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
    match (self.top(), other.top()) {
      (Some(a), Some(b)) => a.ptr_eq(b),
      (None, None) => true,
      _ => false,
    }
  }

  /// What lies at `key` and below.
  pub(crate) fn place(&self, mut key: impl Walk<C>) -> Place<'_, P, C, V, A> {
    let Some(mut node) = self.top() else {
      return Place(None);
    };
    let (i, matched) = loop {
      match find(node, &mut key) {
        Step::Down(i) => node = node.child(i),
        Step::End => return Place(Some(at(node))),
        Step::Leaf(i) => break (i, node.edges()[i].label().len()),
        Step::Off(Off::Inside(i, matched)) => break (i, matched),
        Step::Off(_) => return Place(None),
      }
    };
    let (label, target) = along(&node.edges()[i]);
    Place(Some((&label[matched..], target)))
  }

  /// Calls `f` for each entry of `marks` at whose key the two tries do not have the same
  /// [`place`](Self::place), once and in no particular order.
  ///
  /// It goes down all three together, and nowhere where the two have the same. So it
  /// takes time for what is different, and not for what is marked.
  pub(crate) fn for_each_changed<M, B: Allocator>(
    &self,
    base: &Self,
    marks: &Root<P, C, M, B>,
    mut f: impl FnMut(&M),
  ) {
    let Some(top) = marks.top() else {
      return;
    };
    let [old, new] = [base, self].map(|trie| Place(trie.top().map(at)));
    let mut waiting = std::vec![(old, new, at(top))];
    while let Some((old, new, (label, target))) = waiting.pop() {
      if old.is_same(new) {
        continue;
      }
      if !label.is_empty() {
        waiting.push((old.behind(label), new.behind(label), (&[], target)));
        continue;
      }
      if let Some(mark) = target.value() {
        f(mark);
      }
      let Target::Node(node) = target else {
        continue;
      };
      let marks = node.edges();
      match (old.0, new.0) {
        // One look at each edge, unless there are far more of them than of marks.
        (Some(([], Target::Node(old))), Some(([], Target::Node(new))))
          if old.len() + new.len() < 16 * marks.len() =>
        {
          each_difference(old.edges(), new.edges(), |first, old, new| {
            if let Ok(i) = node.search_owned(first) {
              waiting.push((old, new, along(&marks[i])));
            }
          });
        }
        _ => waiting.extend(marks.iter().map(|edge| (old, new, along(edge)))),
      }
    }
  }
}
