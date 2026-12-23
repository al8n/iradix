//! What an edit copies, and that it takes no more stack in a deep trie.

use super::teardown::{deep, on_a_small_stack};
use crate::node::{ArcKind, Link, RcKind, Root, count::Counter};
use core::cell::Cell;
use std::{alloc::Global, collections::BTreeMap, vec, vec::Vec};

type Trie = Root<RcKind, u8, u32, Global>;

/// All nodes, by their keys.
fn nodes(trie: &Trie) -> BTreeMap<Vec<u8>, Link<RcKind, u8, u32, Global>> {
  let mut found = BTreeMap::new();
  let mut waiting: Vec<_> = trie.link().map(|link| (vec![], link)).into_iter().collect();
  while let Some((key, link)) = waiting.pop() {
    for edge in link.node().edges() {
      waiting.push(([key.as_slice(), edge.label()].concat(), edge.child()));
    }
    found.insert(key, link.clone());
  }
  found
}

fn insert(trie: &mut Trie, key: &[u8]) {
  let _ = trie.insert::<[u8], _>(key.iter(), 99).unwrap();
}

fn remove(trie: &mut Trie, key: &[u8]) {
  let _ = trie.remove::<[u8], _>(key.iter()).unwrap();
}

fn take_out(trie: &mut Trie, key: &[u8]) {
  trie
    .upsert_with::<[u8], _, _>(key.iter(), |_| None)
    .unwrap();
}

fn remove_descendants(trie: &mut Trie, key: &[u8]) {
  trie.remove_descendants::<[u8], _>(key.iter()).unwrap();
}

fn delete_prefix(trie: &mut Trie, key: &[u8]) {
  trie.delete_prefix::<[u8], _>(key.iter()).unwrap();
}

/// A snapshot shares all nodes at first. After an edit it shares all but those on the
/// way to the change, and an edit that changes nothing copies nothing.
#[test]
fn an_edit_copies_the_way_down_and_nothing_else() {
  /// An edit, its key, and the nodes that are new after it.
  type Case = (
    fn(&mut Trie, &[u8]),
    &'static [u8],
    &'static [&'static [u8]],
  );
  let cases: &[Case] = &[
    (remove, b"x", &[]),
    (remove, b"bc", &[]),
    (remove, b"abcx", &[]),
    (take_out, b"abx", &[]),
    (take_out, b"bc", &[]),
    (remove_descendants, b"abc", &[]),
    (delete_prefix, b"abx", &[]),
    (insert, b"", &[b""]),
    (insert, b"ab", &[b"", b"a", b"ab"]),
    (insert, b"bc", &[b"", b"b", b"bc"]),
    (insert, b"abx", &[b"", b"a", b"ab", b"abx"]),
    (insert, b"abcd", &[b"", b"a", b"ab", b"abc", b"abcd"]),
    (insert, b"longe", &[b"", b"longe"]),
    (insert, b"lonx", &[b"", b"lon", b"lonx"]),
    // The node keeps two edges.
    (remove, b"ab", &[b"", b"a", b"ab"]),
    // The one above it keeps a value.
    (remove, b"abc", &[b"", b"a", b"ab"]),
    (delete_prefix, b"ab", &[b"", b"a"]),
    // The edge to the node, or to the one above it, now leads to the only one below.
    (remove, b"a", &[b""]),
    (remove, b"b", &[b""]),
    (take_out, b"b", &[b""]),
    (remove, b"bcd", &[b"", b"b"]),
    (remove_descendants, b"ab", &[b"", b"a", b"ab"]),
    (remove_descendants, b"b", &[b"", b"b"]),
    (delete_prefix, b"bc", &[b"", b"b"]),
    (delete_prefix, b"lo", &[b""]),
  ];
  let keys: [&[u8]; 8] = [b"a", b"ab", b"abc", b"abd", b"b", b"bcd", b"bce", b"longer"];
  for (edit, key, expected) in cases {
    let mut trie = Trie::new_in(Global);
    for key in keys {
      insert(&mut trie, key);
    }
    let snapshot = trie.clone();
    let before = nodes(&trie);
    edit(&mut trie, key);
    let after = nodes(&trie);

    let is_new = |(key, link): &(&Vec<u8>, &Link<_, _, _, _>)| {
      before.get(*key).is_none_or(|old| !old.ptr_eq(link))
    };
    let new: Vec<_> = after.iter().filter(is_new).map(|(key, _)| key).collect();
    assert_eq!(new, *expected, "at {key:?}");
    assert!(trie.is_canonical());
    drop(snapshot);
  }
}

/// What an edit has copied is ours, so the next one on the same way changes it in place.
#[test]
fn a_node_is_copied_once() {
  /// Counts its clones.
  struct Counted<'a>(&'a Cell<usize>);

  impl Clone for Counted<'_> {
    fn clone(&self) -> Self {
      self.0.set(self.0.get() + 1);
      Self(self.0)
    }
  }

  let clones = Cell::new(0);
  let mut trie = Root::<RcKind, u8, _, _>::new_in(Global);
  let insert = |trie: &mut Root<RcKind, u8, _, Global>, key: &[u8]| {
    let old = trie.insert::<[u8], _>(key.iter(), Counted(&clones));
    assert!(old.unwrap().is_none());
    clones.get()
  };
  for key in [b"".as_slice(), b"a", b"ab", b"abc", b"b"] {
    assert_eq!(insert(&mut trie, key), 0);
  }
  let snapshot = trie.clone();
  // The values of the nodes on the way, which are copied.
  assert_eq!(insert(&mut trie, b"abx"), 3);
  assert_eq!(insert(&mut trie, b"aby"), 3);
  assert_eq!(insert(&mut trie, b"ac"), 3);
  assert!(trie.delete_exact::<[u8], _>(b"abc".iter()).unwrap());
  assert_eq!(insert(&mut trie, b"bx"), 4);
  assert_eq!(insert(&mut trie, b"by"), 4);
  assert_eq!((snapshot.len(), trie.len()), (5, 9));
}

/// Every kind of edit at the lower end of a chain, in its middle and at its upper end.
fn edit_a_chain<P: Counter>(depth: usize, is_bushy: bool, is_shared: bool) {
  let mut trie = deep::<P>(depth, is_bushy);
  let snapshot = is_shared.then(|| trie.clone());
  let before = trie.len();
  let mut key = vec![0u8; depth];

  key.push(7);
  assert_eq!(trie.insert::<[u8], _>(key.iter(), 7).unwrap(), None);
  trie
    .upsert_with::<[u8], _, _>(key.iter(), |old| old.map(|old| old + 1))
    .unwrap();
  assert_eq!(trie.remove::<[u8], _>(key.iter()).unwrap(), Some(8));
  key.pop();
  assert!(trie.delete_exact::<[u8], _>(key.iter()).unwrap());
  assert_eq!(trie.len(), before - 1);

  let half = depth / 2;
  let left = if is_bushy { 2 * half + 1 } else { half + 1 };
  let gone = trie
    .drain_descendants::<[u8], _>(key[..half].iter())
    .unwrap();
  assert_eq!((trie.len(), gone.len()), (left, before - 1 - left));

  assert_eq!(trie.insert::<[u8], _>([9].iter(), 9).unwrap(), None);
  assert_eq!(trie.remove::<[u8], _>([].iter()).unwrap(), Some(0));
  let others = 1 + usize::from(is_bushy);
  let gone = trie.delete_prefix::<[u8], _>(key[..1].iter()).unwrap();
  assert_eq!((trie.len(), gone), (others, left - others));
  assert_eq!(trie.count_values(), trie.len());
  assert!(trie.is_canonical());

  if let Some(snapshot) = snapshot {
    assert_eq!((snapshot.len(), snapshot.count_values()), (before, before));
    assert_eq!(snapshot.get::<[u8], _>(key.iter()), Some(&depth));
  }
}

#[test]
fn an_edit_does_not_need_stack_for_the_depth() {
  on_a_small_stack(|| {
    let depth = if cfg!(miri) { 60 } else { 100_000 };
    for is_bushy in [false, true] {
      for is_shared in [false, true] {
        edit_a_chain::<ArcKind>(depth, is_bushy, is_shared);
        edit_a_chain::<RcKind>(depth, is_bushy, is_shared);
      }
    }
  });
}
