//! What an edit copies, and that it takes no more stack in a deep trie.

use super::{
  BigAlloc,
  teardown::{deep, on_a_small_stack},
  walk,
};
use crate::node::{ArcKind, Link, RcKind, Root, block::Edge, count::Counter};
use core::cell::Cell;
use std::{
  alloc::Global,
  boxed::Box,
  collections::BTreeMap,
  format,
  panic::{AssertUnwindSafe, catch_unwind},
  string::String,
  vec,
  vec::Vec,
};

type Trie<V> = Root<RcKind, u8, V, Global>;

/// All nodes, by their keys.
fn nodes<V>(trie: &Trie<V>) -> BTreeMap<Vec<u8>, Link<RcKind, u8, V, Global>> {
  let mut found = BTreeMap::new();
  let mut waiting: Vec<_> = trie.link().map(|link| (vec![], link)).into_iter().collect();
  while let Some((key, link)) = waiting.pop() {
    for edge in link.node().edges() {
      if let Some(child) = edge.child() {
        waiting.push(([key.as_slice(), edge.label()].concat(), child));
      }
    }
    found.insert(key, link.clone());
  }
  found
}

fn insert<V: Clone + Default>(trie: &mut Trie<V>, key: &[u8]) {
  let _ = trie.insert(walk(key), V::default()).unwrap();
}

fn remove<V: Clone>(trie: &mut Trie<V>, key: &[u8]) {
  let _ = trie.remove(walk(key)).unwrap();
}

fn take_out<V: Clone>(trie: &mut Trie<V>, key: &[u8]) {
  trie.upsert_with(walk(key), |_| None).unwrap();
}

fn replace<V: Clone + Default>(trie: &mut Trie<V>, key: &[u8]) {
  let value = |_| Some(V::default());
  trie.upsert_with(walk(key), value).unwrap();
}

fn remove_descendants<V: Clone>(trie: &mut Trie<V>, key: &[u8]) {
  trie.remove_descendants(walk(key)).unwrap();
}

fn delete_prefix<V: Clone>(trie: &mut Trie<V>, key: &[u8]) {
  trie.delete_prefix(walk(key)).unwrap();
}

/// An edit, its key, and the nodes that are new after it.
type Case<V> = (
  fn(&mut Trie<V>, &[u8]),
  &'static [u8],
  &'static [&'static [u8]],
);

/// A snapshot shares all nodes at first. After an edit it shares all but the new ones.
fn check_copies<V: Clone + Default>(cases: &[Case<V>]) {
  let keys: [&[u8]; 8] = [b"a", b"ab", b"abc", b"abd", b"b", b"bcd", b"bce", b"longer"];
  for (edit, key, expected) in cases {
    let mut trie = Trie::<V>::new_in(Global);
    for key in keys {
      insert(&mut trie, key);
    }
    let snapshot = trie.clone();
    let before = nodes(&trie);
    edit(&mut trie, key);
    let after = nodes(&trie);
    let new: Vec<_> = after
      .iter()
      .filter(|(key, link)| before.get(*key).is_none_or(|old| !old.ptr_eq(link)))
      .map(|(key, _)| key)
      .collect();
    assert_eq!(new, *expected, "at {key:?}");
    assert!(trie.is_canonical());
    drop(snapshot);
  }
}

/// All nodes are shared but those on the way to the change, and an edit that changes
/// nothing copies nothing.
#[test]
fn an_edit_copies_the_way_down_and_nothing_else() {
  check_copies::<String>(&[
    (remove, b"x", &[]),
    (remove, b"bc", &[]),
    (remove, b"abcx", &[]),
    (take_out, b"abx", &[]),
    (take_out, b"bc", &[]),
    (remove_descendants, b"abc", &[]),
    (delete_prefix, b"abx", &[]),
    (insert, b"", &[b""]),
    (insert, b"ab", &[b"", b"a", b"ab"]),
    (replace, b"abc", &[b"", b"a", b"ab", b"abc"]),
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
  ]);
}

/// Without a node of its own for a value at the end of a key.
#[test]
fn an_edit_copies_no_node_for_a_plain_value() {
  check_copies::<u32>(&[
    (remove, b"bc", &[]),
    (remove, b"abcx", &[]),
    (take_out, b"longerx", &[]),
    (remove_descendants, b"abc", &[]),
    (insert, b"abc", &[b"", b"a", b"ab"]),
    (replace, b"abc", &[b"", b"a", b"ab"]),
    (replace, b"longer", &[b""]),
    (insert, b"abx", &[b"", b"a", b"ab"]),
    // The value of `abc` gets a node, because a key goes on behind it.
    (insert, b"abcd", &[b"", b"a", b"ab", b"abc"]),
    (replace, b"abcd", &[b"", b"a", b"ab", b"abc"]),
    (insert, b"longe", &[b"", b"longe"]),
    (insert, b"lonx", &[b"", b"lon"]),
    (remove, b"ab", &[b"", b"a", b"ab"]),
    (remove, b"abc", &[b"", b"a", b"ab"]),
    (take_out, b"abc", &[b"", b"a", b"ab"]),
    (remove, b"longer", &[b""]),
    (remove, b"a", &[b""]),
    (remove, b"bcd", &[b"", b"b"]),
    // A node that is left with its value alone goes, and the value into the edge.
    (delete_prefix, b"ab", &[b""]),
    (delete_prefix, b"bc", &[b""]),
    (remove_descendants, b"b", &[b""]),
    (remove_descendants, b"ab", &[b"", b"a"]),
    (delete_prefix, b"lo", &[b""]),
  ]);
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
    let old = trie.insert(walk(key), Counted(&clones));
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
  assert!(trie.delete_exact(walk(b"abc")).unwrap());
  assert_eq!(insert(&mut trie, b"bx"), 4);
  assert_eq!(insert(&mut trie, b"by"), 4);
  assert_eq!((snapshot.len(), trie.len()), (5, 9));
}

/// Random keys as programs have them, the same in every run: numbers as text, and hashes.
fn random_keys(count: usize) -> [Vec<Vec<u8>>; 2] {
  let mut state = 0x2545_f491_4f6c_dd1du64;
  let mut next = || {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    state
  };
  let texts: Vec<_> = (0..count)
    .map(|_| format!("{:016x}-{:016x}", next(), next()).into_bytes())
    .collect();
  let hashes: Vec<_> = (0..count)
    .map(|_| [(); 4].map(|()| next().to_be_bytes()).concat())
    .collect();
  [texts, hashes]
}

/// Keys that come one by one cut the long labels again and again, and a removal joins them.
#[test]
fn a_short_label_has_no_buffer_however_it_came_about() {
  let count = if cfg!(miri) { 20 } else { 300 };
  for keys in random_keys(count) {
    let alloc = BigAlloc::default();
    let mut trie = Root::<RcKind, u8, u32, _>::new_in(alloc.clone());
    let check = |trie: &Root<RcKind, u8, u32, BigAlloc>| {
      let mut blocks = 0;
      let mut waiting = vec![trie.link().unwrap().node()];
      while let Some(node) = waiting.pop() {
        let labels = node.edges().iter().map(Edge::label);
        // One for the node, and one for each label that does not fit into its edge.
        blocks += 1 + labels.filter(|label| label.len() > 16).count();
        waiting.extend(node.edges().iter().filter_map(Edge::child).map(Link::node));
      }
      assert_eq!(alloc.live(), blocks);
      assert!(trie.is_canonical());
    };
    for key in &keys {
      assert_eq!(trie.insert(walk(key), 1).unwrap(), None);
      check(&trie);
    }
    for key in &keys[1..] {
      assert_eq!(trie.remove(walk(key)).unwrap(), Some(1));
      check(&trie);
    }
  }
}

/// A value that comes back to its place needs nothing else, also where a removal would join
/// two labels.
#[test]
fn an_update_in_place_neither_allocates_nor_frees() {
  type Boxes = Root<RcKind, u8, Box<usize>, BigAlloc>;

  /// The places of all labels.
  fn labels(trie: &Boxes) -> Vec<*const u8> {
    let mut found = Vec::new();
    let mut waiting = vec![trie.link().unwrap().node()];
    while let Some(node) = waiting.pop() {
      found.extend(node.edges().iter().map(|edge| edge.label().as_ptr()));
      waiting.extend(node.edges().iter().filter_map(Edge::child).map(Link::node));
    }
    found
  }

  let count = if cfg!(miri) { 20 } else { 300 };
  for mut keys in random_keys(count) {
    // Some of the values have one edge below them.
    let prefixes: Vec<_> = keys
      .iter()
      .step_by(3)
      .map(|key| key[..20].to_vec())
      .collect();
    keys.extend(prefixes);
    let alloc = BigAlloc::default();
    let mut trie = Boxes::new_in(alloc.clone());
    for (i, key) in keys.iter().enumerate() {
      assert_eq!(trie.insert(walk(key), Box::new(i)).unwrap(), None);
    }

    let next = |old: Option<Box<usize>>| old.map(|number| Box::new(*number + 1));
    let calls = || (alloc.allocations(), alloc.stats.deallocations.get());
    let before = (labels(&trie), calls());
    for key in &keys {
      trie.upsert_with(walk(key), next).unwrap();
    }
    assert_eq!((labels(&trie), calls()), before);

    // This one makes the room for a removal first, and does not keep it.
    let before = (labels(&trie), alloc.live());
    for key in &keys {
      trie.try_upsert_with(walk(key), next).unwrap();
    }
    assert_eq!((labels(&trie), alloc.live()), before);
    for (i, key) in keys.iter().enumerate() {
      assert_eq!(trie.get(walk(key)), Some(&Box::new(i + 2)));
    }
  }
}

/// The closure has the value itself. So the entry goes with it, and the two labels that are
/// left over become one.
#[test]
fn an_entry_goes_when_its_closure_unwinds() {
  let unwind = |old: Option<Box<u32>>| {
    assert!(old.is_none(), "a value");
    old
  };
  // A node with one edge, and a leaf with one beside it.
  let cases: [[&[u8]; 3]; 2] = [
    [b"users", b"users/alice/settings", b"x"],
    [b"users/alice", b"users/bob/settings", b"x"],
  ];
  for keys in cases {
    for tries in [false, true] {
      let alloc = BigAlloc::default();
      let mut trie = Root::<RcKind, u8, Box<u32>, _>::new_in(alloc.clone());
      for key in keys {
        assert_eq!(trie.insert(walk(key), Box::new(1)).unwrap(), None);
      }
      let edit = AssertUnwindSafe(|| {
        if tries {
          trie.try_upsert_with(walk(keys[0]), unwind)
        } else {
          trie.upsert_with(walk(keys[0]), unwind)
        }
      });
      assert!(catch_unwind(edit).is_err());
      assert_eq!((trie.len(), trie.count_values()), (2, 2));
      assert!(trie.is_canonical());
      let one = Box::new(1);
      let left = keys.map(|key| trie.get(walk(key)));
      assert_eq!(left, [None, Some(&one), Some(&one)]);
      drop(trie);
      alloc.assert_empty();
    }
  }
}

/// Every kind of edit at the lower end of a chain, in its middle and at its upper end.
fn edit_a_chain<P: Counter>(depth: usize, is_bushy: bool, is_shared: bool) {
  let mut trie = deep::<P>(depth, is_bushy);
  let snapshot = is_shared.then(|| trie.clone());
  let before = trie.len();
  let mut key = vec![0u8; depth];

  key.push(7);
  assert_eq!(trie.insert(walk(&key), 7).unwrap(), None);
  trie
    .upsert_with(walk(&key), |old| old.map(|old| old + 1))
    .unwrap();
  assert_eq!(trie.remove(walk(&key)).unwrap(), Some(8));
  key.pop();
  assert!(trie.delete_exact(walk(&key)).unwrap());
  assert_eq!(trie.len(), before - 1);

  let half = depth / 2;
  let left = if is_bushy { 2 * half + 1 } else { half + 1 };
  let gone = trie.drain_descendants(walk(&key[..half])).unwrap();
  assert_eq!((trie.len(), gone.len()), (left, before - 1 - left));

  assert_eq!(trie.insert(walk(&[9]), 9).unwrap(), None);
  assert_eq!(trie.remove(walk(&[])).unwrap(), Some(0));
  let others = 1 + usize::from(is_bushy);
  let gone = trie.delete_prefix(walk(&key[..1])).unwrap();
  assert_eq!((trie.len(), gone), (others, left - others));
  assert_eq!(trie.count_values(), trie.len());
  assert!(trie.is_canonical());

  if let Some(snapshot) = snapshot {
    assert_eq!((snapshot.len(), snapshot.count_values()), (before, before));
    assert_eq!(snapshot.get(walk(&key)), Some(&depth));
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
