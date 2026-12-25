//! One step down a trie.

use core::{alloc::Allocator, cmp::Ordering, iter::Peekable};

use super::super::{
  block::{Label, Node, Target},
  count::Counter,
  room::NoRoom,
};
use crate::{RadixKey, SharedAllocator};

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

/// Takes one step from `node`, and what has matched from `key`.
///
/// The first component of an edge is compared in the search and not once more. So
/// one component at least has matched in `Inside` and `Split`, whatever `compare`
/// would say the next time.
pub(super) fn find<'k, K, I, P, V, A>(
  node: Node<'_, P, K::Owned, V, A>,
  key: &mut Peekable<I>,
) -> Step
where
  K: RadixKey + ?Sized + 'k,
  I: Iterator<Item = K::Component<'k>>,
  P: Counter,
  A: Allocator,
{
  let Some(first) = key.peek() else {
    return Step::End;
  };
  let i = match node.search::<K>(first.clone()) {
    Ok(i) => i,
    Err(at) => return Step::Off(Off::New(at)),
  };
  key.next();
  let edge = &node.edges()[i];
  let label = edge.label();
  let matched = 1 + match_prefix::<K, _>(&label[1..], key);
  if matched == label.len() {
    match edge.target() {
      Target::Node(_) => Step::Down(i),
      Target::Value(_) if key.peek().is_none() => Step::Leaf(i),
      Target::Value(_) => Step::Off(Off::Below(i)),
    }
  } else if key.peek().is_none() {
    Step::Off(Off::Inside(i, matched))
  } else {
    Step::Off(Off::Split(i, matched))
  }
}

/// The number of components at the front of `label` that `key` begins with. Takes
/// them from `key`.
fn match_prefix<'k, K, I>(label: &[K::Owned], key: &mut Peekable<I>) -> usize
where
  K: RadixKey + ?Sized + 'k,
  I: Iterator<Item = K::Component<'k>>,
{
  let mut matched = 0;
  for stored in label {
    match key.peek() {
      Some(walked) if K::compare(stored, walked.clone()) == Ordering::Equal => {
        matched += 1;
        key.next();
      }
      _ => break,
    }
  }
  matched
}

/// Collects what is left of a key.
#[inline]
pub(super) fn rest_of<'k, K, I, A>(
  key: &mut Peekable<I>,
  alloc: &A,
) -> Result<Label<K::Owned, A>, NoRoom>
where
  K: RadixKey + ?Sized + 'k,
  I: Iterator<Item = K::Component<'k>>,
  A: SharedAllocator,
{
  Label::collect(key.map(K::to_owned), alloc.clone())
}
