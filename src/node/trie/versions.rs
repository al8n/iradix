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

/// The first component of a [`Side`]'s next edge, and what lies there.
type Head<'a, P, C, V, A> = (&'a C, Place<'a, P, C, V, A>);

/// The beginnings that a [`Place`] has at the current key, in ascending order.
enum Side<'a, P: Counter, C, V, A: Allocator> {
  None,
  One(&'a C, Place<'a, P, C, V, A>),
  Many(&'a [Edge<P, C, V, A>]),
}

impl<'a, P: Counter, C, V, A: Allocator> Side<'a, P, C, V, A> {
  #[inline]
  fn from_place(place: Place<'a, P, C, V, A>) -> Self {
    match place.0 {
      None | Some(([], Target::Value(_))) => Self::None,
      Some(([], Target::Node(node))) => Self::Many(node.edges()),
      Some(([first, ..], _)) => Self::One(first, place),
    }
  }

  #[inline]
  fn len(&self) -> usize {
    match self {
      Self::None => 0,
      Self::One(..) => 1,
      Self::Many(edges) => edges.len(),
    }
  }

  #[inline]
  fn peek(&self) -> Option<Head<'a, P, C, V, A>> {
    match *self {
      Self::None => None,
      Self::One(first, place) => Some((first, place)),
      Self::Many(edges) => edges
        .first()
        .map(|edge| (&edge.label()[0], Place(Some(along(edge))))),
    }
  }

  #[inline]
  fn pop(&mut self) {
    match self {
      Self::None => {}
      Self::One(..) => *self = Self::None,
      Self::Many(edges) => *edges = &edges[1..],
    }
  }
}

/// Goes through the beginnings of two sides in order. Calls `each` once for every first
/// component at which they do not lead to the same.
fn each_difference<'a, P: Counter, C: Component, V, A: Allocator>(
  mut old: Side<'a, P, C, V, A>,
  mut new: Side<'a, P, C, V, A>,
  mut each: impl FnMut(&C, Place<'a, P, C, V, A>, Place<'a, P, C, V, A>),
) {
  loop {
    match (old.peek(), new.peek()) {
      (Some((_, x)), Some((_, y))) if x.is_same(y) => {
        old.pop();
        new.pop();
      }
      (Some((xc, x)), Some((yc, y))) => match xc.order(yc) {
        Ordering::Less => {
          old.pop();
          each(xc, x, Place(None));
        }
        Ordering::Greater => {
          new.pop();
          each(yc, Place(None), y);
        }
        Ordering::Equal => {
          old.pop();
          new.pop();
          each(xc, x, y);
        }
      },
      (Some((xc, x)), None) => {
        old.pop();
        each(xc, x, Place(None));
      }
      (None, Some((yc, y))) => {
        new.pop();
        each(yc, Place(None), y);
      }
      (None, None) => return,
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
      if marks.is_empty() {
        continue;
      }
      let (old_side, new_side) = (Side::from_place(old), Side::from_place(new));
      let limit = if matches!((&old_side, &new_side), (Side::Many(_), Side::Many(_))) {
        16usize.saturating_mul(marks.len())
      } else {
        marks.len().saturating_add(1)
      };
      if old_side.len().saturating_add(new_side.len()) < limit {
        each_difference(old_side, new_side, |first, old, new| {
          if let Ok(i) = node.search_owned(first) {
            waiting.push((old, new, along(&marks[i])));
          }
        });
      } else {
        waiting.extend(marks.iter().map(|edge| (old, new, along(edge))));
      }
    }
  }
}
