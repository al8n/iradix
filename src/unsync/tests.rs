use super::*;
use crate::{RadixKey, Utf8, node::Link};
use proptest::prelude::*;
use std::{boxed::Box, collections::BTreeMap, string::String, vec, vec::Vec};

type Trie = Radix<u8, u32>;

fn bytes(s: &[u8]) -> Vec<u8> {
  s.to_vec()
}

#[test]
fn new_is_empty() {
  let t: Trie = Radix::new();
  assert!(t.is_empty());
  assert_eq!(t.len(), 0);
  assert_eq!(t.get(b"x".as_slice()), None);
}

#[test]
fn new_is_const() {
  // `new` must be usable in a const context (no allocation until first insert).
  const EMPTY: Trie = Radix::new();
  assert!(EMPTY.is_empty());
}

#[test]
fn empty_trie_reads_are_safe() {
  let t: Trie = Radix::new();
  assert_eq!(t.get(b"x".as_slice()), None);
  assert_eq!(t.get_ancestor(b"x".as_slice()), None);
  assert_eq!(t.strict_ancestor(b"x".as_slice()), None);
  assert!(!t.has_ancestor(b"x".as_slice()));
  assert_eq!(t.values().count(), 0);
  assert_eq!(t.ancestors(b"x".as_slice()).count(), 0);
  assert_eq!(t.descendants(b"x".as_slice()).count(), 0);
}

#[test]
fn remove_and_drain_on_empty_trie() {
  let mut t: Trie = Radix::new();
  assert_eq!(t.remove(b"x".as_slice()), None);
  assert_eq!(t.remove_descendants(b"x".as_slice()), 0);
  assert!(t.drain_descendants(b"x".as_slice()).is_empty());
  assert!(t.is_empty());
}

#[test]
fn insert_get_roundtrip() {
  let mut t: Trie = Radix::new();
  assert_eq!(t.insert(&bytes(b"abc"), 1), None);
  assert_eq!(t.insert(&bytes(b"abd"), 2), None);
  assert_eq!(t.insert(&bytes(b"ab"), 3), None);
  assert_eq!(t.get(b"abc".as_slice()), Some(&1));
  assert_eq!(t.get(b"abd".as_slice()), Some(&2));
  assert_eq!(t.get(b"ab".as_slice()), Some(&3));
  assert_eq!(t.get(b"a".as_slice()), None);
  assert_eq!(t.len(), 3);
}

#[test]
fn insert_overwrites_returns_old() {
  let mut t: Trie = Radix::new();
  assert_eq!(t.insert(&bytes(b"k"), 1), None);
  assert_eq!(t.insert(&bytes(b"k"), 2), Some(1));
  assert_eq!(t.get(b"k".as_slice()), Some(&2));
  assert_eq!(t.len(), 1);
}

#[test]
fn empty_key_insert_get() {
  let mut t: Trie = Radix::new();
  assert_eq!(t.insert(&bytes(b""), 7), None);
  assert_eq!(t.get(b"".as_slice()), Some(&7));
  assert!(t.contains(b"".as_slice()));
  assert_eq!(t.len(), 1);
}

// ----- unit tests: split -------------------------------------------------

#[test]
fn common_prefix_split() {
  // Insert "abc" then "abd": the shared "ab" edge must split.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  t.insert(&bytes(b"abd"), 2);
  assert_eq!(t.get(b"abc".as_slice()), Some(&1));
  assert_eq!(t.get(b"abd".as_slice()), Some(&2));
  // A non-leaf split node at "ab" holds no value.
  assert_eq!(t.get(b"ab".as_slice()), None);
}

#[test]
fn split_with_key_as_prefix_of_existing() {
  // Insert "abc", then "a": the edge "abc" splits at "a".
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  t.insert(&bytes(b"a"), 2);
  assert_eq!(t.get(b"abc".as_slice()), Some(&1));
  assert_eq!(t.get(b"a".as_slice()), Some(&2));
  assert_eq!(t.get(b"ab".as_slice()), None);
}

// ----- unit tests: merge -------------------------------------------------

#[test]
fn single_child_merge_on_remove() {
  // "ab" + "abc": removing "ab" leaves a single child; the node must merge so
  // "abc" is still one compressed edge from the root.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"ab"), 1);
  t.insert(&bytes(b"abc"), 2);
  assert_eq!(t.remove(b"ab".as_slice()), Some(1));
  assert_eq!(t.get(b"abc".as_slice()), Some(&2));
  assert_eq!(t.get(b"ab".as_slice()), None);
  assert_eq!(t.len(), 1);
  // After the merge there is exactly one edge from the root, labelled "abc".
  assert_eq!(t.root_child_count(), 1);
}

#[test]
fn root_is_never_merged() {
  // A single entry under the root: the root stays as a (valueless) root with one
  // child; it must not collapse into its child.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  assert_eq!(t.root_child_count(), 1);
  assert!(!t.root_has_value());
}

#[test]
fn remove_prunes_and_merges_chain() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  assert_eq!(t.remove(b"ab".as_slice()), Some(2));
  // "a" and "abc" remain; the chain a -> ab -> abc collapses to a -> abc.
  assert_eq!(t.get(b"a".as_slice()), Some(&1));
  assert_eq!(t.get(b"abc".as_slice()), Some(&3));
  assert_eq!(t.len(), 2);
}

#[test]
fn remove_nonexistent_is_none() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  assert_eq!(t.remove(b"abd".as_slice()), None);
  assert_eq!(t.remove(b"ab".as_slice()), None);
  assert_eq!(t.remove(b"abcd".as_slice()), None);
  assert_eq!(t.len(), 1);
}

// ----- ancestors ---------------------------------------------------------

#[test]
fn get_ancestor_is_inclusive() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"abc"), 3);
  // exact match counts as its own ancestor
  assert_eq!(t.get_ancestor(b"abc".as_slice()), Some(&3));
  // longest covered prefix
  assert_eq!(t.get_ancestor(b"abcd".as_slice()), Some(&3));
  assert_eq!(t.get_ancestor(b"ab".as_slice()), Some(&1));
  assert_eq!(t.get_ancestor(b"a".as_slice()), Some(&1));
  assert_eq!(t.get_ancestor(b"x".as_slice()), None);
}

#[test]
fn strict_ancestor_excludes_exact() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"abc"), 3);
  assert_eq!(t.strict_ancestor(b"abc".as_slice()), Some(&1));
  assert_eq!(t.strict_ancestor(b"abcd".as_slice()), Some(&3));
  assert_eq!(t.strict_ancestor(b"a".as_slice()), None);
}

#[test]
fn has_ancestor() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  assert!(t.has_ancestor(b"abc".as_slice()));
  assert!(t.has_ancestor(b"a".as_slice()));
  assert!(!t.has_ancestor(b"x".as_slice()));
}

// ----- descendants / bulk -------------------------------------------------

#[test]
fn remove_descendants_keeps_self() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"ac"), 3);
  t.insert(&bytes(b"b"), 4);
  let removed = t.remove_descendants(b"a".as_slice());
  assert_eq!(removed, 2); // ab, ac
  assert_eq!(t.get(b"a".as_slice()), Some(&1)); // self kept
  assert_eq!(t.get(b"ab".as_slice()), None);
  assert_eq!(t.get(b"ac".as_slice()), None);
  assert_eq!(t.get(b"b".as_slice()), Some(&4));
  assert_eq!(t.len(), 2);
}

#[test]
fn drain_shared_subtree_clones_not_moves() {
  // When the drained subtree is shared with a snapshot, drain must clone values
  // out (not move), leaving the snapshot intact.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"a/b"), 2);
  t.insert(&bytes(b"a/b/c"), 3);
  let snap = t.clone(); // shares the whole "a" subtree

  let mut drained = t.drain_descendants(b"a".as_slice());
  drained.sort_unstable();
  assert_eq!(drained, vec![2, 3]);
  assert_eq!(t.get(b"a".as_slice()), Some(&1));
  assert_eq!(t.get(b"a/b".as_slice()), None);

  // The snapshot still has everything (values were cloned, not stolen).
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"a/b".as_slice()), Some(&2));
  assert_eq!(snap.get(b"a/b/c".as_slice()), Some(&3));
  assert_eq!(snap.len(), 3);
}

#[test]
fn drain_descendants_returns_values() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  let mut drained = t.drain_descendants(b"a".as_slice());
  drained.sort_unstable();
  assert_eq!(drained, vec![2, 3]);
  assert_eq!(t.get(b"a".as_slice()), Some(&1));
  assert_eq!(t.len(), 1);
}

#[test]
fn descendants_of_nonexistent_prefix() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  // "x" matches nothing
  assert_eq!(t.remove_descendants(b"x".as_slice()), 0);
  // "ab" is a prefix that ends mid-edge; "abc" is a strict descendant
  assert_eq!(t.remove_descendants(b"ab".as_slice()), 1);
  assert_eq!(t.get(b"abc".as_slice()), None);
}

#[test]
fn values_and_ancestors_descendants_iter() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  t.insert(&bytes(b"b"), 4);

  let mut all: Vec<u32> = t.values().copied().collect();
  all.sort_unstable();
  assert_eq!(all, vec![1, 2, 3, 4]);

  let mut anc: Vec<u32> = t.ancestors(b"abc".as_slice()).copied().collect();
  anc.sort_unstable();
  assert_eq!(anc, vec![1, 2, 3]); // inclusive

  let mut desc: Vec<u32> = t.descendants(b"a".as_slice()).copied().collect();
  desc.sort_unstable();
  assert_eq!(desc, vec![2, 3]); // strict descendants
}

#[test]
fn clear_empties() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.clear();
  assert!(t.is_empty());
  assert_eq!(t.get(b"a".as_slice()), None);
}

// ----- strings -----------------------------------------------------------

#[test]
fn a_trie_of_strings_gives_strings_back() {
  let mut t: Radix<Utf8, u32> = Radix::new();
  // The two letters have their first byte in common, so a node lies inside of them.
  t.insert("héllo", 1);
  t.insert(&String::from("hèllo"), 2);
  t.insert("漢字", 3);
  t.insert("漢", 4);
  t.insert("😀", 5);
  t.insert("", 0);
  assert!(t.is_canonical());

  let expected = ["", "hèllo", "héllo", "漢", "漢字", "😀"].map(String::from);
  assert!(t.keys().eq(expected.clone()));
  let mut entries = t.iter();
  assert_eq!(entries.next_back_ref(), Some(("😀", &5)));
  assert_eq!(entries.next_ref(), Some(("", &0)));
  assert_eq!(entries.next_ref(), Some(("hèllo", &2)));
  let mut below = t.walk_prefix_strict("漢");
  assert_eq!(below.next_ref(), Some(("漢字", &3)));
  assert_eq!(below.next_back_ref(), None);
  assert!(t.values().eq(&[0, 2, 1, 4, 3, 5]));
  assert_eq!(t.minimum(), Some((String::new(), &0)));
  assert_eq!(t.maximum(), Some((String::from("😀"), &5)));
  let path = [("", 0), ("漢", 4), ("漢字", 3)].map(|(key, value)| (String::from(key), value));
  let found: Vec<_> = t
    .walk_path("漢字!")
    .map(|(key, value)| (key, *value))
    .collect();
  assert_eq!(found, path);
  let range = t.range::<str, _>((Bound::Excluded("hèllo"), Bound::Included("漢")));
  assert!(range.map(|(key, _)| key).eq(expected[2..4].iter().cloned()));
  assert_eq!(t.get_ancestor("漢方"), Some(&4));
  assert_eq!(t.remove("hèllo"), Some(2));
  assert_eq!((t.get("héllo"), t.get("hèllo")), (Some(&1), None));

  // Characters have a trie of their own.
  let mut t: Radix<char, u32> = Radix::new();
  let key = ['é', 'x'];
  t.insert(&key, 1);
  assert_eq!(t.minimum(), Some((key.to_vec(), &1)));
}

#[test]
fn what_is_no_string_is_refused_where_it_is_written() {
  /// Ends inside a character, and its components come one by one.
  struct Half;
  impl RadixKey for Half {
    type Component<'a> = u8;
    type Stored = Utf8;
    type Iter<'a> = core::array::IntoIter<u8, 2>;

    fn components(&self) -> Self::Iter<'_> {
      [b'a', 0xc3].into_iter()
    }

    fn to_stored(c: u8) -> Utf8 {
      Utf8::new(c)
    }

    fn compare(owned: &Utf8, walked: u8) -> Ordering {
      owned.as_byte().cmp(&walked)
    }
  }

  let half = &Utf8::slice("aé")[..2];
  let mut t: Radix<Utf8, u32> = Radix::new();
  let refuses = |t: &mut Radix<Utf8, u32>, edit: fn(&mut Radix<Utf8, u32>)| {
    let before = t.len();
    let error = catch_unwind(AssertUnwindSafe(|| edit(t))).unwrap_err();
    let text = error.downcast_ref::<String>().unwrap();
    assert!(text.contains("not UTF-8"), "{text}");
    assert_eq!((t.len(), t.count_values()), (before, before));
  };
  for _ in 0..2 {
    refuses(&mut t, |t| {
      drop(t.insert(&Utf8::slice("aé")[..2], 2).map(Box::new))
    });
    refuses(&mut t, |t| drop(t.insert(&Half, 2).map(Box::new)));
    refuses(&mut t, |t| drop(t.try_insert(&Half, 2).map(Box::new)));
    refuses(&mut t, |t| {
      t.upsert_with(&Utf8::slice("aé")[..2], |_| Some(2))
    });
    refuses(&mut t, |t| t.upsert_with(&Half, |_| Some(2)));
    // Once more with an entry in the trie.
    t.insert("aé", 1);
  }

  // A question can end inside a character.
  t.insert("a", 7);
  assert_eq!((t.get(half), t.get(&Half)), (None, None));
  assert_eq!(
    (t.get_ancestor(half), t.get_ancestor(&Half)),
    (Some(&7), Some(&7))
  );
  assert!(t.walk_prefix(half).eq([(String::from("aé"), &1)]));
  assert_eq!((t.remove(half), t.remove(&Half)), (None, None));
  assert_eq!(t.delete_prefix(&Half), 1);
  // A whole string in another form is the same key.
  assert_eq!(t.insert(Utf8::slice("a"), 8), Some(7));
}

/// A key that is another one each time that somebody looks at it, now in one piece and now
/// component by component.
struct Fickle {
  looks: Cell<usize>,
  keys: [&'static [u8]; 3],
}

impl Fickle {
  fn look(&self) -> &[u8] {
    let looks = self.looks.get();
    self.looks.set(looks + 1);
    self.keys[looks % self.keys.len()]
  }
}

impl RadixKey for Fickle {
  type Component<'a> = &'a u8;
  type Stored = u8;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  fn components(&self) -> Self::Iter<'_> {
    self.look().iter()
  }

  fn to_stored(c: &u8) -> u8 {
    *c
  }

  fn compare(owned: &u8, walked: &u8) -> Ordering {
    owned.cmp(walked)
  }

  fn as_stored(&self) -> Option<&[u8]> {
    let in_one_piece = self.looks.get().is_multiple_of(2);
    in_one_piece.then(|| self.look())
  }
}

/// It reads and writes some entry, and the trie stays right.
#[test]
fn a_key_that_changes_under_way_does_no_harm() {
  let key = Fickle {
    looks: Cell::new(0),
    keys: [b"ab", b"abcdefghijklmnopqrstuvwxyz", b"b"],
  };
  let mut t: Trie = Radix::new();
  for n in 0..60 {
    t.insert(&key, n);
    t.insert(&[b'a', n as u8], n);
    let snapshot = t.clone();
    match n % 7 {
      0 => drop(t.remove(&key).map(Box::new)),
      1 => drop(t.delete_exact(&key)),
      2 => t.upsert_with(&key, |old| old.is_none().then_some(n)),
      3 => drop(t.remove_descendants(&key)),
      4 => drop(t.delete_prefix(&key)),
      5 => drop(t.drain_prefix(&key)),
      _ => drop(t.drain_descendants(&key)),
    }
    let _ = (t.get(&key), t.get_ancestor(&key), t.strict_ancestor(&key));
    assert!(t.is_canonical() && snapshot.is_canonical());
    for t in [&t, &snapshot] {
      assert_eq!((t.count_values(), t.iter().count()), (t.len(), t.len()));
    }
    assert!(t.walk_prefix(&key).count() <= t.len());
    assert!(t.ancestors(&key).count() <= 3);
  }
}

#[test]
fn integer_keys_iterate_in_numeric_order() {
  // Big-endian + sign-bit-flip byte keying makes the trie's component order match
  // numeric order, negatives included.
  let mut t: Radix<u8, i32> = Radix::new();
  for k in [5i32, -3, 0, 100, -1, i32::MIN, i32::MAX] {
    t.insert(&k, k);
  }
  let ordered: Vec<i32> = t.values().copied().collect();
  assert_eq!(ordered, vec![i32::MIN, -3, -1, 0, 5, 100, i32::MAX]);
}

#[cfg(feature = "std")]
#[test]
fn path_keys_use_component_ancestors() {
  use std::path::Path;

  let mut t: Radix<std::ffi::OsString, u32> = Radix::new();
  t.insert(Path::new("a/b"), 1);
  t.insert(Path::new("a/b/c"), 2);
  t.insert(Path::new("a/bc"), 3);

  // Component keying: "a/b" is the strict ancestor of "a/b/c"…
  assert_eq!(t.strict_ancestor(Path::new("a/b/c")), Some(&1));
  assert_eq!(t.get_ancestor(Path::new("a/b/c")), Some(&2)); // inclusive: exact
  // …but "a/b" is NOT an ancestor of "a/bc" (byte keying would wrongly match).
  assert_eq!(t.strict_ancestor(Path::new("a/bc")), None);
  // redundant separators normalize to the same key.
  assert_eq!(t.get(Path::new("a//b/./c")), Some(&2));
}

// ----- snapshot isolation & structural sharing ----------------------------

#[test]
fn clone_is_snapshot_isolated() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"k"), 1);
  let snap = t.clone();
  t.insert(&bytes(b"k"), 2);
  t.insert(&bytes(b"k2"), 3);
  assert_eq!(snap.get(b"k".as_slice()), Some(&1));
  assert_eq!(snap.get(b"k2".as_slice()), None);
  assert_eq!(t.get(b"k".as_slice()), Some(&2));
}

#[test]
fn unchanged_subtree_is_shared() {
  // Insert two disjoint subtrees, snapshot, then mutate only one. The untouched
  // subtree must remain physically shared (same child pointer) with the snapshot.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a/w"), 0);
  t.insert(&bytes(b"a/x"), 1);
  t.insert(&bytes(b"b/y"), 2);
  t.insert(&bytes(b"b/z"), 2);
  let snap = t.clone();
  t.insert(&bytes(b"a/z"), 3); // touches only the "a" subtree

  let snap_b = snap.edge_child(&b'b').expect("b edge");
  let t_b = t.edge_child(&b'b').expect("b edge");
  assert!(
    Link::ptr_eq(&snap_b, &t_b),
    "the untouched b subtree must be shared"
  );
  // the mutated "a" subtree must have diverged
  let snap_a = snap.edge_child(&b'a').expect("a edge");
  let t_a = t.edge_child(&b'a').expect("a edge");
  assert!(!Link::ptr_eq(&snap_a, &t_a));
}

#[test]
fn noop_remove_preserves_sharing() {
  // A remove of an absent key must not disturb structural sharing (no needless
  // copy-on-write of the path).
  // Values that have a node, which can be shared.
  let mut t: Radix<u8, Box<u32>> = Radix::new();
  t.insert(&bytes(b"a/x"), Box::new(1));
  t.insert(&bytes(b"b/y"), Box::new(2));
  let snap = t.clone();

  assert_eq!(t.remove(b"a/zzz".as_slice()), None); // absent
  assert_eq!(t.remove(b"nope".as_slice()), None); // absent

  // Both subtrees must still be shared with the snapshot.
  for first in *b"ab" {
    let s = snap.edge_child(&first).expect("edge");
    let l = t.edge_child(&first).expect("edge");
    assert!(Link::ptr_eq(&s, &l), "no-op remove must not break sharing");
  }
}

#[test]
fn noop_drain_preserves_sharing() {
  // Values that have a node, which can be shared.
  let mut t: Radix<u8, Box<u32>> = Radix::new();
  t.insert(&bytes(b"a/x"), Box::new(1));
  t.insert(&bytes(b"b/y"), Box::new(2));
  let snap = t.clone();

  assert_eq!(t.remove_descendants(b"a/x".as_slice()), 0); // leaf: no descendants
  assert_eq!(t.remove_descendants(b"zzz".as_slice()), 0); // absent

  for first in *b"ab" {
    let s = snap.edge_child(&first).expect("edge");
    let l = t.edge_child(&first).expect("edge");
    assert!(Link::ptr_eq(&s, &l), "no-op drain must not break sharing");
  }
}

#[test]
fn batched_edits_are_isolated_from_snapshot() {
  // Single-threaded batching is just a sequence of direct `&mut` calls; a clone
  // taken before the batch is a fully isolated snapshot.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  let snap = t.clone();
  t.insert(&bytes(b"a/b"), 2);
  t.insert(&bytes(b"a/c"), 3);
  t.remove_descendants(b"a".as_slice());
  t.insert(&bytes(b"a"), 9);
  // snapshot taken before the batch is unaffected
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"a/b".as_slice()), None);
  // committed state
  assert_eq!(t.get(b"a".as_slice()), Some(&9));
  assert_eq!(t.get(b"a/b".as_slice()), None);
  assert_eq!(t.len(), 1);
}

// ----- proptest model invariants -----------------------------------------

prop_compose! {
  fn key_strategy()(v in prop::collection::vec(0u8..6, 0..6)) -> Vec<u8> { v }
}

#[derive(Clone, Debug)]
enum Op {
  Insert(Vec<u8>, u32),
  Remove(Vec<u8>),
  DeleteExact(Vec<u8>),
  /// Puts this in the place of what is there, or nothing.
  Upsert(Vec<u8>, Option<u32>),
  RemoveDescendants(Vec<u8>),
  DeletePrefix(Vec<u8>),
  /// `true`: with the value at the key.
  Drain(Vec<u8>, bool),
  Snapshot,
  /// Lets go of this snapshot, if there are so many.
  Forget(usize),
}

fn op_strategy() -> impl Strategy<Value = Op> {
  prop_oneof![
    4 => (key_strategy(), 0u32..1000).prop_map(|(k, v)| Op::Insert(k, v)),
    2 => key_strategy().prop_map(Op::Remove),
    1 => key_strategy().prop_map(Op::DeleteExact),
    2 => (key_strategy(), prop::option::of(0u32..1000)).prop_map(|(k, v)| Op::Upsert(k, v)),
    1 => key_strategy().prop_map(Op::RemoveDescendants),
    1 => key_strategy().prop_map(Op::DeletePrefix),
    1 => (key_strategy(), any::<bool>()).prop_map(|(k, with_key)| Op::Drain(k, with_key)),
    1 => Just(Op::Snapshot),
    1 => (0usize..3).prop_map(Op::Forget),
  ]
}

/// The entries that a bulk removal takes, in the order of the keys.
fn model_drain(model: &mut BTreeMap<Vec<u8>, u32>, prefix: &[u8], with_key: bool) -> Vec<u32> {
  let goes = |k: &[u8]| k.starts_with(prefix) && (with_key || k.len() > prefix.len());
  let values = model
    .iter()
    .filter(|(k, _)| goes(k))
    .map(|(_, v)| *v)
    .collect();
  model.retain(|k, _| !goes(k));
  values
}

// Model: a BTreeMap with the same semantics.
fn model_remove_descendants(model: &mut BTreeMap<Vec<u8>, u32>, prefix: &[u8]) -> usize {
  let victims: Vec<Vec<u8>> = model
    .keys()
    .filter(|k| k.len() > prefix.len() && k.starts_with(prefix))
    .cloned()
    .collect();
  for k in &victims {
    model.remove(k);
  }
  victims.len()
}

fn model_get_ancestor<'a>(model: &'a BTreeMap<Vec<u8>, u32>, key: &[u8]) -> Option<&'a u32> {
  model
    .iter()
    .filter(|(k, _)| key.starts_with(k))
    .max_by_key(|(k, _)| k.len())
    .map(|(_, v)| v)
}

fn model_strict_ancestor<'a>(model: &'a BTreeMap<Vec<u8>, u32>, key: &[u8]) -> Option<&'a u32> {
  model
    .iter()
    .filter(|(k, _)| k.len() < key.len() && key.starts_with(k))
    .max_by_key(|(k, _)| k.len())
    .map(|(_, v)| v)
}

// Proptests run the full case sweep natively but only a handful under miri:
// miri models the target address space (4 GiB on 32-bit targets), and the full
// sweep's cumulative allocations would exhaust it.
fn proptest_cfg() -> ProptestConfig {
  ProptestConfig {
    cases: if cfg!(miri) {
      8
    } else {
      ProptestConfig::default().cases
    },
    ..ProptestConfig::default()
  }
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn model_matches_reference(ops in prop::collection::vec(op_strategy(), 0..if cfg!(miri) { 16 } else { 60 })) {
    let mut trie: Trie = Radix::new();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    let mut snapshots = Vec::new();
    for op in ops {
      match op {
        Op::Snapshot => {
          snapshots.truncate(2);
          snapshots.push((trie.clone(), model.clone()));
        }
        Op::Forget(i) => {
          if i < snapshots.len() {
            snapshots.remove(i);
          }
        }
        Op::Upsert(k, v) => {
          let mut trie_old = None;
          trie.upsert_with(k.as_slice(), |old| {
            trie_old = old;
            v
          });
          let model_old = match v {
            Some(v) => model.insert(k, v),
            None => model.remove(&k),
          };
          prop_assert_eq!(trie_old, model_old);
        }
        Op::DeletePrefix(k) => {
          let n = trie.delete_prefix(k.as_slice());
          prop_assert_eq!(n, model_drain(&mut model, &k, true).len());
        }
        Op::Drain(k, with_key) => {
          let drained = if with_key {
            trie.drain_prefix(k.as_slice())
          } else {
            trie.drain_descendants(k.as_slice())
          };
          prop_assert_eq!(drained, model_drain(&mut model, &k, with_key));
        }
        Op::Insert(k, v) => {
          let trie_old = trie.insert(&k.clone(), v);
          let model_old = model.insert(k, v);
          prop_assert_eq!(trie_old, model_old);
        }
        Op::Remove(k) => {
          let trie_old = trie.remove(k.as_slice());
          let model_old = model.remove(&k);
          prop_assert_eq!(trie_old, model_old);
        }
        Op::DeleteExact(k) => {
          let deleted = trie.delete_exact(k.as_slice());
          let expected = model.remove(&k).is_some();
          prop_assert_eq!(deleted, expected);
        }
        Op::RemoveDescendants(k) => {
          let n = trie.remove_descendants(k.as_slice());
          let m = model_remove_descendants(&mut model, &k);
          prop_assert_eq!(n, m);
        }
      }
      prop_assert_eq!(trie.len(), model.len());
      // the incrementally-tracked len matches a full structural walk
      prop_assert_eq!(trie.len(), trie.count_values());
      // the trie stays path-compressed after every operation
      prop_assert!(trie.is_canonical());
      // every model entry is retrievable; containment holds (insert parent ⇒
      // children subsumed under the same prefix)
      for (k, v) in &model {
        prop_assert_eq!(trie.get(k.as_slice()), Some(v));
      }
      // no snapshot sees an edit
      for (snapshot, model) in &snapshots {
        prop_assert_eq!(snapshot.len(), model.len());
        prop_assert!(snapshot.is_canonical());
        prop_assert!(snapshot.iter().eq(model.iter().map(|(k, v)| (k.clone(), v))));
      }
    }
    // exhaustive query agreement over the small key space
    for a in 0u8..6 {
      let key = [a, a];
      prop_assert_eq!(trie.get_ancestor(key.as_slice()), model_get_ancestor(&model, &key));
      prop_assert_eq!(trie.strict_ancestor(key.as_slice()), model_strict_ancestor(&model, &key));
    }
  }

  #[test]
  fn snapshot_isolation(ops in prop::collection::vec(op_strategy(), 0..40)) {
    let mut trie: Trie = Radix::new();
    for op in &ops {
      if let Op::Insert(k, v) = op { trie.insert(&k.clone(), *v); }
    }
    let snap = trie.clone();
    // Capture the snapshot's full contents before mutating.
    let before: Vec<(Vec<u8>, u32)> = {
      let mut m = Vec::new();
      for a in 0u8..6 {
        for b in 0u8..6 {
          for k in [vec![], vec![a], vec![a, b]] {
            if let Some(v) = snap.get(k.as_slice()) {
              m.push((k, *v));
            }
          }
        }
      }
      m.sort();
      m.dedup();
      m
    };
    // Mutate the live trie.
    for op in ops {
      match op {
        Op::Insert(k, v) => { trie.insert(&k, v); }
        Op::Remove(k) => { trie.remove(k.as_slice()); }
        Op::DeleteExact(k) => { trie.delete_exact(k.as_slice()); }
        Op::Upsert(k, v) => { trie.upsert_with(k.as_slice(), |_| v); }
        Op::RemoveDescendants(k) => { trie.remove_descendants(k.as_slice()); }
        Op::DeletePrefix(k) => { trie.delete_prefix(k.as_slice()); }
        Op::Drain(k, _) => { trie.drain_prefix(k.as_slice()); }
        Op::Snapshot | Op::Forget(_) => {}
      }
    }
    // The snapshot is unchanged.
    let after: Vec<(Vec<u8>, u32)> = {
      let mut m = Vec::new();
      for a in 0u8..6 {
        for b in 0u8..6 {
          for k in [vec![], vec![a], vec![a, b]] {
            if let Some(v) = snap.get(k.as_slice()) {
              m.push((k, *v));
            }
          }
        }
      }
      m.sort();
      m.dedup();
      m
    };
    prop_assert_eq!(before, after);
  }
}

use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

thread_local! {
  // Clones remaining before the next `KeyBomb::clone` panics; `None` = disarmed.
  static KEY_FUSE: Cell<Option<usize>> = const { Cell::new(None) };
  // As above, for `ValBomb::clone`.
  static VAL_FUSE: Cell<Option<usize>> = const { Cell::new(None) };
}

fn tick(fuse: &'static std::thread::LocalKey<Cell<Option<usize>>>) {
  fuse.with(|c| {
    if let Some(n) = c.get() {
      if n == 0 {
        c.set(None);
        panic!("armed clone fuse fired");
      }
      c.set(Some(n - 1));
    }
  });
}

/// A component `C` whose `Clone` panics on an armed invocation.
#[derive(PartialEq, Eq, PartialOrd, Ord, Debug)]
struct KeyBomb(u8);

impl Clone for KeyBomb {
  fn clone(&self) -> Self {
    tick(&KEY_FUSE);
    Self(self.0)
  }
}

/// A value whose `Clone` panics on an armed invocation.
#[derive(PartialEq, Eq, Debug)]
struct ValBomb(u32);

impl Clone for ValBomb {
  fn clone(&self) -> Self {
    tick(&VAL_FUSE);
    Self(self.0)
  }
}

fn key(bytes: &[u8]) -> Vec<KeyBomb> {
  bytes.iter().map(|&b| KeyBomb(b)).collect()
}

#[test]
fn split_panic_in_label_clone_keeps_trie_consistent() {
  // Edge "[1,2,3]" from the root. Inserting "[1,2,4]" splits it at "[1,2]". A
  // component is cloned for the new key's rest ("[4]"), and in a node that a
  // snapshot shares also for both halves of the label.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1, 2, 3]), 100);
  let snapshot = t.clone();

  // Whichever of the four clones unwinds, the edge is still there.
  for at in 0..4 {
    KEY_FUSE.with(|c| c.set(Some(at)));
    let r = catch_unwind(AssertUnwindSafe(|| t.insert(&key(&[1, 2, 4]), 200)));
    KEY_FUSE.with(|c| c.set(None));
    assert!(r.is_err(), "the armed split clone must have panicked");
    assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&100));
    assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), None);
    assert_eq!(t.len(), 1);
    assert_eq!(t.count_values(), 1);
  }

  // In a node of our own both halves move. What is cloned is the rest of the key, and
  // the first component of each edge of the new node, for its list.
  drop(snapshot);
  for at in 0..3 {
    KEY_FUSE.with(|c| c.set(Some(at)));
    let r = catch_unwind(AssertUnwindSafe(|| t.insert(&key(&[1, 2, 4]), 200)));
    assert!(r.is_err());
    assert_eq!(t.len(), 1);
    assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&100));
  }
  KEY_FUSE.with(|c| c.set(Some(3)));
  assert_eq!(t.insert(&key(&[1, 2, 4]), 200), None);
  KEY_FUSE.with(|c| c.set(None));
  assert_eq!(t.len(), 2);
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&100));
  assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), Some(&200));
}

#[test]
fn merge_moves_labels_and_returns_value() {
  // "[1,2]" + "[1,2,3]": removing "[1,2]" leaves a valueless single-child node
  // that merges its label with the grandchild's. The merge MOVES both labels (it
  // owns them — the child was un-shared on the way down), so it performs no
  // `C` clone and cannot panic: the removed value is always returned and
  // `len` stays accurate. Arming the label fuse on the very first clone proves the
  // merge clones nothing.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1, 2]), 10);
  t.insert(&key(&[1, 2, 3]), 20);
  assert_eq!(t.len(), 2);

  // `remove` is iterator-native: it materializes no key (both the existence pass
  // and the unlink pass walk the key by reference). Arm on the very first clone —
  // which would be the merge's — to prove the merge clones nothing.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.remove(key(&[1, 2]).as_slice())));
  KEY_FUSE.with(|c| c.set(None));

  assert!(r.is_ok(), "the merge must not clone, so it cannot panic");
  assert_eq!(r.unwrap(), Some(10), "the removed value is returned");
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&20));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), None);
  assert_eq!(t.len(), 1);
  assert_eq!(t.count_values(), 1);
  assert_eq!(t.root_child_count(), 1); // merged into a single edge
}

#[test]
fn drain_descendants_panic_in_value_clone_keeps_trie_intact() {
  // Draining clones every descendant value out FIRST; a panic there must leave
  // the trie and `len` completely untouched (nothing unlinked yet).
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 2, 3]), ValBomb(3));
  assert_eq!(t.len(), 3);

  // Phase 1 clones the two descendant values; fire on the second clone.
  VAL_FUSE.with(|c| c.set(Some(1)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.drain_descendants(key(&[1]).as_slice())
  }));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the armed value clone must have panicked");

  // Nothing was unlinked: all three keys still resolve and `len` is unchanged.
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(3)));
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
}

#[test]
fn remove_descendants_never_clones_values_and_survives_label_panic() {
  // `remove_descendants` is count-only: it must not clone any `V` (so a `V`
  // whose clone always panics is fine), and a `C` clone panic during
  // re-compression must still leave `len` accurate and survivors resolvable.
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 2, 3]), ValBomb(3));
  assert_eq!(t.len(), 3);

  // Arm the VALUE fuse to fire on the very first value clone: if the count-only
  // path ever clones a value, this test fails.
  VAL_FUSE.with(|c| c.set(Some(0)));
  let removed = catch_unwind(AssertUnwindSafe(|| {
    t.remove_descendants(key(&[1]).as_slice())
  }));
  VAL_FUSE.with(|c| c.set(None));
  assert_eq!(
    removed.ok(),
    Some(2),
    "remove_descendants must not clone any value"
  );
  assert_eq!(t.len(), 1);
  assert_eq!(t.count_values(), 1);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
}

#[test]
fn delete_prefix_on_shared_trie_never_clones_removed_values() {
  // `delete_prefix` is count-only and node-inclusive. Even on a SHARED trie — where
  // mutation copies the path to the prefix — it must not clone the VALUES being
  // removed (it unlinks the doomed edge rather than copying the subtree). So a value
  // whose clone always panics, stored at and below the deleted prefix, is fine. The
  // prefix is a direct child of the (valueless) root, so no ancestor value is on the
  // copied path either, making the expected value-clone count exactly zero.
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 3]), ValBomb(3));
  let snap = t.clone(); // share the whole subtree
  assert_eq!(t.len(), 3);

  VAL_FUSE.with(|c| c.set(Some(0))); // panic on ANY value clone
  let removed = catch_unwind(AssertUnwindSafe(|| t.delete_prefix(key(&[1]).as_slice())));
  VAL_FUSE.with(|c| c.set(None));

  assert_eq!(
    removed.ok(),
    Some(3),
    "delete_prefix must not clone any removed value, even on a shared trie"
  );
  assert_eq!(t.len(), 0);
  assert_eq!(t.count_values(), 0);
  // The snapshot is untouched (structural sharing preserved).
  assert_eq!(snap.len(), 3);
  assert_eq!(snap.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
}

#[test]
fn drain_prefix_on_shared_trie_returns_values_without_corrupting_snapshot() {
  // `drain_prefix` clones values out in phase 1 (its contract), then phase 2 unlinks
  // the doomed edge WITHOUT re-cloning (no `make_mut` on the subtree). On a shared
  // trie the snapshot must be left intact and the returned values correct.
  let mut t: Radix<u8, u32> = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"ac"), 3);
  let snap = t.clone();

  let mut drained = t.drain_prefix(b"a".as_slice());
  drained.sort_unstable();
  assert_eq!(drained, vec![1, 2, 3], "node-inclusive: a, ab, ac");
  assert_eq!(t.len(), 0);
  // Snapshot intact — phase 2 unlinked from the live copy only.
  assert_eq!(snap.len(), 3);
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"ac".as_slice()), Some(&3));
}

#[test]
fn delete_prefix_may_clone_a_retained_ancestor_value() {
  // The copy-on-write boundary: delete_prefix clones no REMOVED value, but on a
  // shared trie it still duplicates the RETAINED ancestors on the path to the
  // prefix — including their values, exactly like every mutator. This documents
  // that the no-removed-value guarantee does NOT extend to retained ancestors.
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1)); // retained ancestor — has a value
  t.insert(&key(&[1, 2]), ValBomb(2)); // the deleted prefix
  let snap = t.clone(); // share the path
  assert_eq!(t.len(), 2);

  // No key is materialized (delete_prefix is iterator-native), so the only value
  // clone is the COW copy of the retained ancestor `[1]` on the path to the prefix.
  // Arm the VALUE fuse on that first value clone.
  VAL_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.delete_prefix(key(&[1, 2]).as_slice())
  }));
  VAL_FUSE.with(|c| c.set(None));

  assert!(
    r.is_err(),
    "copy-on-write of the retained ancestor's value panicked (the documented boundary)"
  );
  // Strong exception: the panic before any unlink leaves the trie and `len` intact.
  assert_eq!(t.len(), 2);
  assert_eq!(t.count_values(), 2);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
  assert_eq!(snap.len(), 2);
}

#[test]
fn remove_descendants_merge_moves_labels_keeps_len() {
  // Shape: root -> [1](v) -> [2](valueless) -> { [3] -> {[30](v),[31](v)}, [4](v) }.
  // Removing the strict descendants of [1,2,3] empties [3] (pruned), dropping the
  // [2] node to a single child [4], which then merges ([2] ++ [4]). That merge
  // MOVES labels (no clone), so the removal cannot panic mid-recompression: `len`
  // is corrected and every survivor resolves. Arming the label fuse on the first
  // clone proves the merge clones nothing.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2, 3, 30]), 30);
  t.insert(&key(&[1, 2, 3, 31]), 31);
  t.insert(&key(&[1, 2, 4]), 4);
  assert_eq!(t.len(), 4);

  // `remove_descendants` is iterator-native: it materializes no key. Arm on the
  // very first clone — which would be the merge's — to prove the merge clones
  // nothing.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.remove_descendants(key(&[1, 2, 3]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));

  assert_eq!(
    r.ok(),
    Some(2),
    "two strict descendants removed, no clone or panic"
  );
  assert_eq!(t.len(), 2);
  assert_eq!(t.count_values(), 2);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), Some(&4));
  assert_eq!(t.get(key(&[1, 2, 3, 30]).as_slice()), None);
}

#[test]
fn drain_descendants_merge_moves_labels_returns_values() {
  // Same shape as the remove_descendants merge case, but draining. The descendant
  // values are cloned out in phase 1; phase 2 then unlinks and re-compresses (the
  // [2] ++ [4] merge). That merge MOVES labels, so phase 2 performs no clone and
  // cannot panic — the drained values are never lost. The label fuse armed on the
  // first clone proves the post-unlink merge clones nothing.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2, 3, 30]), 30);
  t.insert(&key(&[1, 2, 3, 31]), 31);
  t.insert(&key(&[1, 2, 4]), 4);
  assert_eq!(t.len(), 4);

  // `drain_descendants` is iterator-native: it materializes no key (phase 1 clones
  // only the `u32` values). Arm on the very first clone — which would be the
  // merge's — to prove the post-unlink merge clones nothing.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.drain_descendants(key(&[1, 2, 3]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));

  assert!(
    r.is_ok(),
    "the post-unlink merge must not clone, so it cannot panic"
  );
  let mut drained = r.unwrap();
  drained.sort_unstable();
  assert_eq!(drained, vec![30, 31], "both drained values are returned");
  assert_eq!(t.len(), 2);
  assert_eq!(t.count_values(), 2);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), Some(&4));
}

// ----- shared-snapshot panic safety (len order + split detach) -------------
//
// The fuses above fired during *post*-mutation re-compression. These cases force
// the failure point *earlier*: a SHARED trie makes `make_mut` clone each node on
// the path BEFORE the value is taken/unlinked, and a poisoned `Ord` makes an edge
// split fail at its ordering step. Both must leave `len` and the trie unchanged.

use core::cmp::Ordering;

/// A component whose `Ord` panics when either operand is poisoned; its `Clone`,
/// `PartialEq`, and `Eq` are ordinary. Poisoning only an inserted key's divergent
/// component makes a split's ordering comparison panic — after the child lookup
/// (which compares the shared first component) and the prefix check (which uses
/// `PartialEq`) have already run.
#[derive(Clone, Debug)]
struct OrdBomb {
  byte: u8,
  poison: bool,
}

impl PartialEq for OrdBomb {
  fn eq(&self, other: &Self) -> bool {
    self.byte == other.byte
  }
}

impl Eq for OrdBomb {}

impl PartialOrd for OrdBomb {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for OrdBomb {
  fn cmp(&self, other: &Self) -> Ordering {
    if self.poison || other.poison {
      panic!("armed Ord poison fired");
    }
    self.byte.cmp(&other.byte)
  }
}

fn ord_key(bytes: &[u8]) -> Vec<OrdBomb> {
  bytes
    .iter()
    .map(|&byte| OrdBomb {
      byte,
      poison: false,
    })
    .collect()
}

fn ord_key_poison_last(bytes: &[u8]) -> Vec<OrdBomb> {
  let last = bytes.len() - 1;
  bytes
    .iter()
    .enumerate()
    .map(|(i, &byte)| OrdBomb {
      byte,
      poison: i == last,
    })
    .collect()
}

#[test]
fn remove_panic_in_make_mut_before_take_keeps_len() {
  // A shared trie forces `remove` to copy-on-write: `make_mut` clones each node on
  // the path before the value is taken. A panic in that clone must leave `len` and
  // the trie exactly as they were — the take never ran.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1, 2, 3]), 1);
  t.insert(&key(&[1, 2, 4]), 2);
  let snap = t.clone();
  assert_eq!(t.len(), 2);

  // `remove` materializes no key, and the existence pass only reads, so the FIRST
  // `KeyBomb` clone is the copy-on-write `make_mut` of the shared path (cloning the
  // root edge's label). Arm on it — it fires before any value is taken.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.remove(key(&[1, 2, 3]).as_slice())));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the make_mut clone must have panicked");

  assert_eq!(t.len(), 2);
  assert_eq!(t.count_values(), 2);
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), Some(&2));
  drop(snap);
}

#[test]
fn remove_descendants_panic_in_make_mut_before_unlink_keeps_len() {
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2]), 2);
  t.insert(&key(&[1, 2, 3]), 3);
  let snap = t.clone();
  assert_eq!(t.len(), 3);

  // `remove_descendants` materializes no key, and the existence pass only reads, so
  // the FIRST `KeyBomb` clone is the copy-on-write `make_mut` of the shared path.
  // Arm on it — it fires before anything is unlinked.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.remove_descendants(key(&[1]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the make_mut clone must have panicked");

  // Nothing was unlinked: `len` and every key are unchanged.
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&2));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&3));
  drop(snap);
}

#[test]
fn drain_descendants_panic_in_make_mut_before_unlink_keeps_len() {
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2]), 2);
  t.insert(&key(&[1, 2, 3]), 3);
  let snap = t.clone();
  assert_eq!(t.len(), 3);

  // Phase 1 clones only the `u32` values (no key is materialized); the panic is in
  // Phase 2's `make_mut` (the copy-on-write of the shared path), before anything is
  // unlinked. The FIRST `KeyBomb` clone is that make_mut, so arm on it.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.drain_descendants(key(&[1]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the make_mut clone must have panicked");

  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&2));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&3));
  drop(snap);
}

#[test]
fn split_panic_in_ord_keeps_subtree_and_len() {
  // Edge "ab" from the root. Inserting "ac" splits at "a" and orders the new leaf
  // ("c") against the old child ("b"); poisoning "c" makes that ordering panic.
  // The original "ab" subtree and `len` must survive — the split detaches nothing
  // until the ordering has succeeded.
  let mut t: Radix<OrdBomb, u32> = Radix::new();
  t.insert(&ord_key(b"ab"), 1);
  let snap = t.clone();
  assert_eq!(t.len(), 1);

  let r = catch_unwind(AssertUnwindSafe(|| {
    t.insert(&ord_key_poison_last(b"ac"), 2)
  }));
  assert!(r.is_err(), "the split ordering Ord must have panicked");

  assert_eq!(t.get(ord_key(b"ab").as_slice()), Some(&1));
  assert_eq!(t.get(ord_key(b"ac").as_slice()), None);
  assert_eq!(t.len(), 1);
  assert_eq!(t.count_values(), 1);
  drop(snap);
}

// ----- go-immutable-radix parity: min/max ---------------------------------

#[test]
fn min_max_on_empty() {
  let t: Trie = Radix::new();
  assert_eq!(t.minimum(), None);
  assert_eq!(t.maximum(), None);
}

#[test]
fn min_max_populated() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"abc"), 2);
  t.insert(&bytes(b"abd"), 3);
  t.insert(&bytes(b"b"), 4);
  // "a" < "abc" < "abd" < "b" lexicographically.
  assert_eq!(t.minimum(), Some((bytes(b"a"), &1)));
  assert_eq!(t.maximum(), Some((bytes(b"b"), &4)));
}

#[test]
fn min_max_with_empty_key_and_single() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b""), 9);
  t.insert(&bytes(b"z"), 5);
  // the empty key sorts before every other key
  assert_eq!(t.minimum(), Some((bytes(b""), &9)));
  assert_eq!(t.maximum(), Some((bytes(b"z"), &5)));

  let mut one: Trie = Radix::new();
  one.insert(&bytes(b"solo"), 7);
  assert_eq!(one.minimum(), Some((bytes(b"solo"), &7)));
  assert_eq!(one.maximum(), Some((bytes(b"solo"), &7)));
}

// ----- delete_prefix / drain_prefix (node-inclusive) ----------------------

#[test]
fn delete_prefix_is_node_inclusive() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"ac"), 3);
  t.insert(&bytes(b"b"), 4);
  // removes "a" AND its strict descendants ("ab", "ac")
  assert_eq!(t.delete_prefix(b"a".as_slice()), 3);
  assert_eq!(t.get(b"a".as_slice()), None);
  assert_eq!(t.get(b"ab".as_slice()), None);
  assert_eq!(t.get(b"ac".as_slice()), None);
  assert_eq!(t.get(b"b".as_slice()), Some(&4));
  assert_eq!(t.len(), 1);
  assert!(t.is_canonical());
}

#[test]
fn delete_prefix_vs_remove_descendants() {
  // remove_descendants keeps the value at the key; delete_prefix removes it too.
  let mut keep: Trie = Radix::new();
  let mut nuke: Trie = Radix::new();
  for t in [&mut keep, &mut nuke] {
    t.insert(&bytes(b"x"), 1);
    t.insert(&bytes(b"x/y"), 2);
    t.insert(&bytes(b"x/y/z"), 3);
  }
  assert_eq!(keep.remove_descendants(b"x".as_slice()), 2); // x/y, x/y/z
  assert_eq!(keep.get(b"x".as_slice()), Some(&1)); // kept
  assert_eq!(keep.len(), 1);

  assert_eq!(nuke.delete_prefix(b"x".as_slice()), 3); // x, x/y, x/y/z
  assert_eq!(nuke.get(b"x".as_slice()), None); // removed
  assert!(nuke.is_empty());
}

#[test]
fn delete_prefix_mid_edge_absent_and_empty() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"abc"), 1);
  t.insert(&bytes(b"abd"), 2);
  // "ab" ends mid-edge (no node), yet is a prefix of both → removes both
  assert_eq!(t.delete_prefix(b"ab".as_slice()), 2);
  assert!(t.is_empty());

  // absent prefix is a no-op
  t.insert(&bytes(b"z"), 5);
  assert_eq!(t.delete_prefix(b"q".as_slice()), 0);
  assert_eq!(t.len(), 1);

  // the empty key prefix clears the whole trie
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b""), 0);
  assert_eq!(t.delete_prefix(b"".as_slice()), 3); // z, a, ""
  assert!(t.is_empty());
}

#[test]
fn delete_prefix_noop_preserves_sharing() {
  // Values that have a node, which can be shared.
  let mut t: Radix<u8, Box<u32>> = Radix::new();
  t.insert(&bytes(b"a/x"), Box::new(1));
  t.insert(&bytes(b"b/y"), Box::new(2));
  let snap = t.clone();
  assert_eq!(t.delete_prefix(b"zzz".as_slice()), 0); // absent
  for first in *b"ab" {
    let s = snap.edge_child(&first).expect("edge");
    let l = t.edge_child(&first).expect("edge");
    assert!(
      Link::ptr_eq(&s, &l),
      "a no-op delete_prefix must not break sharing"
    );
  }
}

#[test]
fn drain_prefix_returns_values_ascending() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"ac"), 3);
  t.insert(&bytes(b"b"), 4);
  // value at "a" first, then strict descendants in ascending key order
  assert_eq!(t.drain_prefix(b"a".as_slice()), vec![1, 2, 3]);
  assert_eq!(t.get(b"b".as_slice()), Some(&4));
  assert_eq!(t.len(), 1);
}

#[test]
fn drain_prefix_shared_subtree_clones_not_moves() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"a/b"), 2);
  t.insert(&bytes(b"a/b/c"), 3);
  let snap = t.clone();

  assert_eq!(t.drain_prefix(b"a".as_slice()), vec![1, 2, 3]);
  assert!(t.is_empty());
  // snapshot keeps everything (values were cloned, not stolen)
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"a/b".as_slice()), Some(&2));
  assert_eq!(snap.get(b"a/b/c".as_slice()), Some(&3));
  assert_eq!(snap.len(), 3);
}

// ----- reverse iteration --------------------------------------------------

#[test]
fn values_rev_is_reverse_of_values() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  t.insert(&bytes(b"b"), 4);
  let fwd: Vec<u32> = t.values().copied().collect();
  assert_eq!(fwd, vec![1, 2, 3, 4]); // a, ab, abc, b
  let rev: Vec<u32> = t.values().rev().copied().collect();
  assert_eq!(rev, vec![4, 3, 2, 1]);
}

#[test]
fn descendants_rev_is_reverse_strict() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 0); // excluded (strict)
  t.insert(&bytes(b"a/x"), 1);
  t.insert(&bytes(b"a/y"), 2);
  t.insert(&bytes(b"a/z"), 3);
  let fwd: Vec<u32> = t.descendants(b"a".as_slice()).copied().collect();
  assert_eq!(fwd, vec![1, 2, 3]);
  let rev: Vec<u32> = t.descendants(b"a".as_slice()).rev().copied().collect();
  assert_eq!(rev, vec![3, 2, 1]);
}

#[test]
fn rev_iters_empty() {
  let t: Trie = Radix::new();
  assert_eq!(t.values().rev().count(), 0);
  assert_eq!(t.descendants(b"x".as_slice()).rev().count(), 0);
}

// ----- range / seek_lower_bound -------------------------------------------

use core::ops::Bound;

fn rng(t: &Trie, lo: Bound<&[u8]>, hi: Bound<&[u8]>) -> Vec<(Vec<u8>, u32)> {
  t.range::<[u8], _>((lo, hi)).map(|(k, v)| (k, *v)).collect()
}

#[test]
fn range_all_bound_combinations() {
  use core::ops::Bound::{Excluded, Included, Unbounded};
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"b"), 2);
  t.insert(&bytes(b"c"), 3);
  t.insert(&bytes(b"d"), 4);
  let all = vec![
    (bytes(b"a"), 1),
    (bytes(b"b"), 2),
    (bytes(b"c"), 3),
    (bytes(b"d"), 4),
  ];

  // Unbounded × Unbounded → everything.
  assert_eq!(rng(&t, Unbounded, Unbounded), all);
  // start bounds, open end.
  assert_eq!(
    rng(&t, Included(b"b"), Unbounded),
    vec![(bytes(b"b"), 2), (bytes(b"c"), 3), (bytes(b"d"), 4)]
  );
  assert_eq!(
    rng(&t, Excluded(b"b"), Unbounded),
    vec![(bytes(b"c"), 3), (bytes(b"d"), 4)]
  );
  // open start, end bounds.
  assert_eq!(
    rng(&t, Unbounded, Included(b"c")),
    vec![(bytes(b"a"), 1), (bytes(b"b"), 2), (bytes(b"c"), 3)]
  );
  assert_eq!(
    rng(&t, Unbounded, Excluded(b"c")),
    vec![(bytes(b"a"), 1), (bytes(b"b"), 2)]
  );
  // both ends, every kind combination.
  assert_eq!(
    rng(&t, Included(b"b"), Included(b"c")),
    vec![(bytes(b"b"), 2), (bytes(b"c"), 3)]
  );
  assert_eq!(
    rng(&t, Included(b"b"), Excluded(b"c")),
    vec![(bytes(b"b"), 2)]
  );
  assert_eq!(
    rng(&t, Excluded(b"b"), Included(b"c")),
    vec![(bytes(b"c"), 3)]
  );
  // nothing strictly between adjacent keys.
  assert_eq!(rng(&t, Excluded(b"b"), Excluded(b"c")), vec![]);
  // single element.
  assert_eq!(
    rng(&t, Included(b"b"), Included(b"b")),
    vec![(bytes(b"b"), 2)]
  );
  // empty (degenerate) ranges.
  assert_eq!(rng(&t, Included(b"c"), Excluded(b"c")), vec![]);
  assert_eq!(rng(&t, Excluded(b"c"), Included(b"c")), vec![]);
  // inverted bounds yield nothing rather than panicking.
  assert_eq!(rng(&t, Included(b"d"), Included(b"a")), vec![]);
  // spanning across the interior.
  assert_eq!(
    rng(&t, Excluded(b"a"), Excluded(b"d")),
    vec![(bytes(b"b"), 2), (bytes(b"c"), 3)]
  );
}

#[test]
fn range_prefix_spanning() {
  use core::ops::Bound::{Excluded, Included, Unbounded};
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  t.insert(&bytes(b"b"), 4);
  // a proper prefix as a lower bound includes the whole subtree below it
  assert_eq!(
    rng(&t, Included(b"a"), Excluded(b"b")),
    vec![(bytes(b"a"), 1), (bytes(b"ab"), 2), (bytes(b"abc"), 3)]
  );
  // excluding the prefix key keeps its descendants
  assert_eq!(
    rng(&t, Excluded(b"a"), Unbounded),
    vec![(bytes(b"ab"), 2), (bytes(b"abc"), 3), (bytes(b"b"), 4)]
  );
  // a bound that diverges mid-edge below the edge includes the subtree
  assert_eq!(
    rng(&t, Included(b"aa"), Unbounded),
    vec![(bytes(b"ab"), 2), (bytes(b"abc"), 3), (bytes(b"b"), 4)]
  );
  // a bound that diverges mid-edge above the edge excludes the subtree
  assert_eq!(rng(&t, Included(b"ac"), Unbounded), vec![(bytes(b"b"), 4)]);
}

#[test]
fn seek_lower_bound_positions() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"c"), 3);
  t.insert(&bytes(b"e"), 5);
  let seek = |k: &[u8]| -> Vec<u32> { t.seek_lower_bound(k).map(|(_, v)| *v).collect() };
  // lands exactly on a stored key
  assert_eq!(seek(b"c"), vec![3, 5]);
  // lands between two keys
  assert_eq!(seek(b"b"), vec![3, 5]);
  // before all keys
  assert_eq!(seek(b""), vec![1, 3, 5]);
  assert_eq!(seek(b"a"), vec![1, 3, 5]);
  // after all keys
  assert_eq!(seek(b"f"), vec![]);
  assert_eq!(seek(b"z"), vec![]);
  // on the last key
  assert_eq!(seek(b"e"), vec![5]);
}

#[test]
fn reverse_seek_lower_bound_positions() {
  // The descending mirror of `seek_lower_bound_positions` (go's
  // `SeekReverseLowerBound`): keys `<= search`, largest first.
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"c"), 3);
  t.insert(&bytes(b"e"), 5);
  let rseek = |k: &[u8]| -> Vec<u32> {
    t.range::<[u8], _>((Bound::Unbounded, Bound::Included(k)))
      .rev()
      .map(|(_, v)| *v)
      .collect()
  };
  assert_eq!(rseek(b"c"), vec![3, 1]); // exact stored key
  assert_eq!(rseek(b"d"), vec![3, 1]); // between two keys
  assert_eq!(rseek(b"e"), vec![5, 3, 1]); // last key
  assert_eq!(rseek(b"z"), vec![5, 3, 1]); // after all keys
  assert_eq!(rseek(b"a"), vec![1]); // first key
  assert_eq!(rseek(b""), vec![]); // the empty key is the smallest — nothing is below it
  assert_eq!(rseek(b"`"), vec![]); // below every key

  // Mixed-length keys exercise the mid-edge / shared-prefix seeding.
  let mut m: Trie = Radix::new();
  for (i, k) in [
    b"a1".as_slice(),
    b"abc",
    b"barbazboo",
    b"f",
    b"foo",
    b"found",
    b"zap",
    b"zip",
  ]
  .into_iter()
  .enumerate()
  {
    m.insert(k, i as u32);
  }
  let keys = |k: &[u8]| -> Vec<Vec<u8>> {
    m.range::<[u8], _>((Bound::Unbounded, Bound::Included(k)))
      .rev()
      .map(|(k, _)| k)
      .collect()
  };
  // "f" is a prefix of "foo"/"found": keys <= "foo" excludes "found"/"zap"/"zip".
  assert_eq!(
    keys(b"foo"),
    vec![
      b"foo".to_vec(),
      b"f".to_vec(),
      b"barbazboo".to_vec(),
      b"abc".to_vec(),
      b"a1".to_vec()
    ]
  );
  // "fom" < "foo": both "foo" and "found" drop out; "f" (a proper prefix) stays.
  assert_eq!(
    keys(b"fom"),
    vec![
      b"f".to_vec(),
      b"barbazboo".to_vec(),
      b"abc".to_vec(),
      b"a1".to_vec()
    ]
  );
  // above everything: the full set, descending.
  assert_eq!(
    keys(b"zzz"),
    vec![
      b"zip".to_vec(),
      b"zap".to_vec(),
      b"found".to_vec(),
      b"foo".to_vec(),
      b"f".to_vec(),
      b"barbazboo".to_vec(),
      b"abc".to_vec(),
      b"a1".to_vec()
    ]
  );
}

#[test]
fn range_rev_descending_with_bounds() {
  let mut t: Trie = Radix::new();
  for (k, v) in [(b"a".as_slice(), 1u32), (b"b", 2), (b"c", 3), (b"d", 4)] {
    t.insert(k, v);
  }
  let rr = |r: (Bound<&[u8]>, Bound<&[u8]>)| -> Vec<(Vec<u8>, u32)> {
    t.range::<[u8], _>(r).rev().map(|(k, v)| (k, *v)).collect()
  };
  assert_eq!(
    rr((Bound::Unbounded, Bound::Unbounded)),
    vec![
      (b"d".to_vec(), 4),
      (b"c".to_vec(), 3),
      (b"b".to_vec(), 2),
      (b"a".to_vec(), 1)
    ]
  );
  assert_eq!(
    rr((
      Bound::Included(b"b".as_slice()),
      Bound::Included(b"c".as_slice())
    )),
    vec![(b"c".to_vec(), 3), (b"b".to_vec(), 2)]
  );
  assert_eq!(
    rr((
      Bound::Excluded(b"a".as_slice()),
      Bound::Excluded(b"d".as_slice())
    )),
    vec![(b"c".to_vec(), 3), (b"b".to_vec(), 2)]
  );
}

#[test]
fn descendants_inclusive_includes_prefix_key() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"ab"), 2);
  t.insert(&bytes(b"abc"), 3);
  t.insert(&bytes(b"b"), 9);
  // strict excludes the value at the prefix; inclusive includes it.
  assert_eq!(
    t.descendants(b"a".as_slice()).copied().collect::<Vec<_>>(),
    vec![2, 3]
  );
  assert_eq!(
    t.descendants_inclusive(b"a".as_slice())
      .copied()
      .collect::<Vec<_>>(),
    vec![1, 2, 3]
  );
  // a prefix that is not itself a key: inclusive == strict (the two agree).
  let mut t2: Trie = Radix::new();
  t2.insert(&bytes(b"xy"), 1);
  t2.insert(&bytes(b"xz"), 2);
  assert_eq!(
    t2.descendants_inclusive(b"x".as_slice())
      .copied()
      .collect::<Vec<_>>(),
    vec![1, 2]
  );
  // absent prefix: empty.
  assert_eq!(
    t.descendants_inclusive(b"zzz".as_slice())
      .copied()
      .collect::<Vec<u32>>(),
    Vec::<u32>::new()
  );
}

#[test]
fn clone_fork_is_bidirectionally_isolated() {
  // go-immutable-radix's `TestClone`: two independent forks; edits to each are
  // invisible to the other and to the original (both directions).
  let mut base: Trie = Radix::new();
  base.insert(&bytes(b"shared"), 0);
  let mut a = base.clone();
  let mut b = base.clone();
  a.insert(&bytes(b"a-only"), 1);
  b.insert(&bytes(b"b-only"), 2);
  assert_eq!(a.get(b"a-only".as_slice()), Some(&1));
  assert_eq!(a.get(b"b-only".as_slice()), None);
  assert_eq!(b.get(b"b-only".as_slice()), Some(&2));
  assert_eq!(b.get(b"a-only".as_slice()), None);
  assert_eq!(base.len(), 1); // the original is untouched by either fork
  assert!(base.get(b"a-only".as_slice()).is_none());
  assert!(base.get(b"b-only".as_slice()).is_none());
}

#[test]
fn walk_prefix_and_path_yield_keys() {
  let mut t: Trie = Radix::new();
  t.insert(&bytes(b"a"), 1);
  t.insert(&bytes(b"a/b"), 2);
  t.insert(&bytes(b"a/b/c"), 3);
  t.insert(&bytes(b"b"), 9);
  let kv = |it: Range<'_, u8, u32>| -> Vec<(Vec<u8>, u32)> { it.map(|(k, v)| (k, *v)).collect() };
  // walk_prefix is node-inclusive (includes the "a" key); ascending (key, value).
  assert_eq!(
    kv(t.walk_prefix(b"a".as_slice())),
    vec![(bytes(b"a"), 1), (bytes(b"a/b"), 2), (bytes(b"a/b/c"), 3)]
  );
  // strict excludes the "a" key itself.
  assert_eq!(
    kv(t.walk_prefix_strict(b"a".as_slice())),
    vec![(bytes(b"a/b"), 2), (bytes(b"a/b/c"), 3)]
  );
  // descending form reverses the order.
  assert_eq!(
    t.walk_prefix(b"a".as_slice())
      .rev()
      .map(|(k, v)| (k, *v))
      .collect::<Vec<_>>(),
    vec![(bytes(b"a/b/c"), 3), (bytes(b"a/b"), 2), (bytes(b"a"), 1)]
  );
  // walk_path: the stored keys that are prefixes of "a/b/c", root-to-key.
  assert_eq!(
    t.walk_path(b"a/b/c".as_slice())
      .map(|(k, v)| (k, *v))
      .collect::<Vec<_>>(),
    vec![(bytes(b"a"), 1), (bytes(b"a/b"), 2), (bytes(b"a/b/c"), 3)]
  );
  assert_eq!(
    t.walk_path(b"a/b/c".as_slice())
      .rev()
      .map(|(k, v)| (k, *v))
      .collect::<Vec<_>>(),
    vec![(bytes(b"a/b/c"), 3), (bytes(b"a/b"), 2), (bytes(b"a"), 1)]
  );
}

// ----- proptest: ordered ops vs a BTreeMap oracle -------------------------

fn model_range(
  model: &BTreeMap<Vec<u8>, u32>,
  lo: Bound<&[u8]>,
  hi: Bound<&[u8]>,
) -> Vec<(Vec<u8>, u32)> {
  model
    .iter()
    .filter(|(k, _)| {
      let k = k.as_slice();
      let lo_ok = match lo {
        Bound::Unbounded => true,
        Bound::Included(b) => k >= b,
        Bound::Excluded(b) => k > b,
      };
      let hi_ok = match hi {
        Bound::Unbounded => true,
        Bound::Included(b) => k <= b,
        Bound::Excluded(b) => k < b,
      };
      lo_ok && hi_ok
    })
    .map(|(k, v)| (k.clone(), *v))
    .collect()
}

fn model_delete_prefix(model: &mut BTreeMap<Vec<u8>, u32>, prefix: &[u8]) -> usize {
  let victims: Vec<Vec<u8>> = model
    .keys()
    .filter(|k| k.starts_with(prefix))
    .cloned()
    .collect();
  for k in &victims {
    model.remove(k);
  }
  victims.len()
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn ordered_ops_match_model(
    entries in prop::collection::vec((key_strategy(), 0u32..1000), 0..if cfg!(miri) { 12 } else { 40 }),
    lo_k in key_strategy(),
    hi_k in key_strategy(),
    del in key_strategy(),
  ) {
    let mut trie: Trie = Radix::new();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    for (k, v) in entries {
      trie.insert(&k.clone(), v);
      model.insert(k, v);
    }

    // minimum / maximum.
    prop_assert_eq!(
      trie.minimum().map(|(k, v)| (k, *v)),
      model.iter().next().map(|(k, v)| (k.clone(), *v))
    );
    prop_assert_eq!(
      trie.maximum().map(|(k, v)| (k, *v)),
      model.iter().next_back().map(|(k, v)| (k.clone(), *v))
    );

    // forward / reverse value order.
    let fwd: Vec<u32> = trie.values().copied().collect();
    let model_vals: Vec<u32> = model.values().copied().collect();
    prop_assert_eq!(&fwd, &model_vals);
    let rev: Vec<u32> = trie.values().rev().copied().collect();
    let mut want_rev = model_vals.clone();
    want_rev.reverse();
    prop_assert_eq!(rev, want_rev);

    // range over every bound-kind combination on two random pivots.
    let los = [
      Bound::Unbounded,
      Bound::Included(lo_k.as_slice()),
      Bound::Excluded(lo_k.as_slice()),
    ];
    let his = [
      Bound::Unbounded,
      Bound::Included(hi_k.as_slice()),
      Bound::Excluded(hi_k.as_slice()),
    ];
    for &lo in &los {
      for &hi in &his {
        let got: Vec<(Vec<u8>, u32)> =
          trie.range::<[u8], _>((lo, hi)).map(|(k, v)| (k, *v)).collect();
        prop_assert_eq!(got, model_range(&model, lo, hi));
      }
    }

    // seek_lower_bound == range(key..).
    let seek: Vec<(Vec<u8>, u32)> = trie.seek_lower_bound(del.as_slice()).map(|(k, v)| (k, *v)).collect();
    prop_assert_eq!(seek, model_range(&model, Bound::Included(del.as_slice()), Bound::Unbounded));

    // strict descendants forward / reverse.
    let d_fwd: Vec<u32> = trie.descendants(del.as_slice()).copied().collect();
    let d_want: Vec<u32> = model
      .iter()
      .filter(|(k, _)| k.len() > del.len() && k.starts_with(&del))
      .map(|(_, v)| *v)
      .collect();
    prop_assert_eq!(&d_fwd, &d_want);
    let d_rev: Vec<u32> = trie.descendants(del.as_slice()).rev().copied().collect();
    let mut d_rev_want = d_want.clone();
    d_rev_want.reverse();
    prop_assert_eq!(d_rev, d_rev_want);

    // In reverse it is the reverse of the forward range, over every bound-kind combination.
    for &lo in &los {
      for &hi in &his {
        let got_rev: Vec<(Vec<u8>, u32)> = trie
          .range::<[u8], _>((lo, hi)).rev()
          .map(|(k, v)| (k, *v))
          .collect();
        let mut want_rev = model_range(&model, lo, hi);
        want_rev.reverse();
        prop_assert_eq!(got_rev, want_rev);
      }
    }

    // seek_reverse_lower_bound(k) == reverse of range(..=k): keys <= k, descending.
    let rseek: Vec<(Vec<u8>, u32)> = trie
      .range::<[u8], _>((Bound::Unbounded, Bound::Included(del.as_slice()))).rev()
      .map(|(k, v)| (k, *v))
      .collect();
    let mut rseek_want = model_range(&model, Bound::Unbounded, Bound::Included(del.as_slice()));
    rseek_want.reverse();
    prop_assert_eq!(rseek, rseek_want);

    // node-inclusive descendants == strict descendants plus the value at the key,
    // in ascending key order.
    let inc: Vec<u32> = trie
      .descendants_inclusive(del.as_slice())
      .copied()
      .collect();
    let inc_want: Vec<u32> = model
      .iter()
      .filter(|(k, _)| k.starts_with(&del))
      .map(|(_, v)| *v)
      .collect();
    prop_assert_eq!(inc, inc_want);

    // ancestors(k) == the stored keys that are prefixes of k (inclusive), ascending.
    let anc: Vec<u32> = trie.ancestors(del.as_slice()).copied().collect();
    let anc_want: Vec<u32> = model
      .iter()
      .filter(|(k, _)| del.starts_with(k.as_slice()))
      .map(|(_, v)| *v)
      .collect();
    prop_assert_eq!(anc, anc_want);

    // walk_prefix (inclusive) == model keys with del as a prefix, (key, value) asc.
    let wp: Vec<(Vec<u8>, u32)> = trie.walk_prefix(del.as_slice()).map(|(k, v)| (k, *v)).collect();
    let wp_want: Vec<(Vec<u8>, u32)> = model
      .iter()
      .filter(|(k, _)| k.starts_with(&del))
      .map(|(k, v)| (k.clone(), *v))
      .collect();
    prop_assert_eq!(&wp, &wp_want);
    let wpr: Vec<(Vec<u8>, u32)> = trie
      .walk_prefix(del.as_slice()).rev()
      .map(|(k, v)| (k, *v))
      .collect();
    let mut wp_rev_want = wp_want.clone();
    wp_rev_want.reverse();
    prop_assert_eq!(wpr, wp_rev_want);

    // walk_prefix_strict == model keys strictly extending del.
    let wps: Vec<(Vec<u8>, u32)> = trie
      .walk_prefix_strict(del.as_slice())
      .map(|(k, v)| (k, *v))
      .collect();
    let wps_want: Vec<(Vec<u8>, u32)> = model
      .iter()
      .filter(|(k, _)| k.len() > del.len() && k.starts_with(&del))
      .map(|(k, v)| (k.clone(), *v))
      .collect();
    prop_assert_eq!(&wps, &wps_want);
    let wpsr: Vec<(Vec<u8>, u32)> = trie
      .walk_prefix_strict(del.as_slice()).rev()
      .map(|(k, v)| (k, *v))
      .collect();
    let mut wps_rev_want = wps_want.clone();
    wps_rev_want.reverse();
    prop_assert_eq!(wpsr, wps_rev_want);

    // walk_path == model keys that are prefixes of del (inclusive), root-to-key.
    let wpath: Vec<(Vec<u8>, u32)> = trie.walk_path(del.as_slice()).map(|(k, v)| (k, *v)).collect();
    let wpath_want: Vec<(Vec<u8>, u32)> = model
      .iter()
      .filter(|(k, _)| del.starts_with(k.as_slice()))
      .map(|(k, v)| (k.clone(), *v))
      .collect();
    prop_assert_eq!(&wpath, &wpath_want);
    let wpathr: Vec<(Vec<u8>, u32)> = trie
      .walk_path(del.as_slice()).rev()
      .map(|(k, v)| (k, *v))
      .collect();
    let mut wpath_rev_want = wpath_want.clone();
    wpath_rev_want.reverse();
    prop_assert_eq!(wpathr, wpath_rev_want);

    // drain_prefix returns the at-or-below values in ascending key order, and is
    // the value-returning twin of delete_prefix.
    let drained = trie.drain_prefix(del.as_slice());
    let mut model_after = model.clone();
    let n = model_delete_prefix(&mut model_after, &del);
    let want_drained: Vec<u32> = model
      .iter()
      .filter(|(k, _)| k.starts_with(&del))
      .map(|(_, v)| *v)
      .collect();
    prop_assert_eq!(&drained, &want_drained);
    prop_assert_eq!(drained.len(), n);

    // delete_prefix removes the same set (count + resulting trie).
    let removed = trie.delete_prefix(del.as_slice());
    // drain already removed them, so a second delete is a no-op.
    prop_assert_eq!(removed, 0);
    model = model_after;
    prop_assert_eq!(trie.len(), model.len());
    prop_assert_eq!(trie.len(), trie.count_values());
    prop_assert!(trie.is_canonical());
    for (k, v) in &model {
      prop_assert_eq!(trie.get(k.as_slice()), Some(v));
    }
  }
}

// ----- panic-safety: delete_prefix / drain_prefix --------------------------

#[test]
fn delete_prefix_panic_in_make_mut_before_unlink_keeps_len() {
  // A shared trie forces copy-on-write: `make_mut` clones each node on the path
  // (and thus its `KeyBomb` labels) before anything is unlinked. A panic there
  // must leave `len` and every key exactly as they were.
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2]), 2);
  t.insert(&key(&[1, 2, 3]), 3);
  // Stays, so that the node above has to be copied: without it the whole trie would go.
  t.insert(&key(&[9]), 9);
  let snap = t.clone();
  assert_eq!(t.len(), 4);

  // `delete_prefix` materializes no key, and the existence pass only reads, so the
  // FIRST `KeyBomb` clone is the copy-on-write `make_mut` of the shared path. Arm on
  // it — it fires before anything is unlinked.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.delete_prefix(key(&[1]).as_slice())));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the make_mut clone must have panicked");

  assert_eq!(t.len(), 4);
  assert_eq!(t.count_values(), 4);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&2));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&3));
  drop(snap);
}

#[test]
fn drain_prefix_panic_in_make_mut_before_unlink_keeps_len() {
  let mut t: Radix<KeyBomb, u32> = Radix::new();
  t.insert(&key(&[1]), 1);
  t.insert(&key(&[1, 2]), 2);
  t.insert(&key(&[1, 2, 3]), 3);
  // Stays, so that the node above has to be copied: without it the whole trie would go.
  t.insert(&key(&[9]), 9);
  let snap = t.clone();
  assert_eq!(t.len(), 4);

  // Phase 1 clones only the `u32` values (no key is materialized); the panic is in
  // Phase 2's make_mut (the copy-on-write of the shared path), before anything is
  // unlinked. The FIRST `KeyBomb` clone is that make_mut, so arm on it.
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.drain_prefix(key(&[1]).as_slice())));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the make_mut clone must have panicked");

  assert_eq!(t.len(), 4);
  assert_eq!(t.count_values(), 4);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&1));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&3));
  drop(snap);
}

#[test]
fn drain_prefix_panic_in_value_clone_keeps_trie_intact() {
  // drain_prefix clones the value at the key and every descendant value out FIRST
  // (Phase 1); a panic there must leave the trie and `len` completely untouched.
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 2, 3]), ValBomb(3));
  assert_eq!(t.len(), 3);

  // Phase 1 clones value-at-key (1) then descendants (2, 3); fire on the 2nd.
  VAL_FUSE.with(|c| c.set(Some(1)));
  let r = catch_unwind(AssertUnwindSafe(|| t.drain_prefix(key(&[1]).as_slice())));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the armed value clone must have panicked");

  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(3)));
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
}

// ----- delete_exact, upsert_with, and wide-node coverage ------------------

#[derive(Debug)]
struct UnsyncCountVal {
  val: u32,
  clones: std::rc::Rc<Cell<usize>>,
}

impl UnsyncCountVal {
  fn new(val: u32, clones: &std::rc::Rc<Cell<usize>>) -> Self {
    Self {
      val,
      clones: std::rc::Rc::clone(clones),
    }
  }
}

impl Clone for UnsyncCountVal {
  fn clone(&self) -> Self {
    self.clones.set(self.clones.get() + 1);
    Self {
      val: self.val,
      clones: std::rc::Rc::clone(&self.clones),
    }
  }
}

#[test]
fn delete_exact_empty_missing_root_and_zero_clones_on_shared() {
  use std::rc::Rc;

  let clones = Rc::new(Cell::new(0usize));
  let cv = |v: u32| UnsyncCountVal::new(v, &clones);

  // Empty trie misses cleanly.
  let mut t: Radix<u8, UnsyncCountVal> = Radix::new();
  assert!(!t.delete_exact(b"x".as_slice()));
  assert!(!t.delete_exact(b"".as_slice()));
  assert!(t.is_empty());

  // Sole empty root key deleted from shared trie with zero value clones.
  t.insert(b"".as_slice(), cv(1));
  let snap_solo = t.clone();
  assert!(t.delete_exact(b"".as_slice()));
  assert!(t.is_empty());
  assert_eq!(snap_solo.get(b"".as_slice()).unwrap().val, 1);
  assert_eq!(clones.get(), 0);

  // Root key with surviving children deleted from shared trie with zero value clones.
  let mut t: Radix<u8, UnsyncCountVal> = Radix::new();
  t.insert(b"".as_slice(), cv(10));
  t.insert(b"a".as_slice(), cv(11));
  t.insert(b"b".as_slice(), cv(12));
  let snap_root = t.clone();
  assert!(t.delete_exact(b"".as_slice()));
  assert!(t.get(b"".as_slice()).is_none());
  assert_eq!(t.get(b"a".as_slice()).unwrap().val, 11);
  assert_eq!(t.get(b"b".as_slice()).unwrap().val, 12);
  assert_eq!(t.len(), 2);
  assert!(t.is_canonical());
  assert_eq!(snap_root.get(b"".as_slice()).unwrap().val, 10);
  assert_eq!(clones.get(), 0);

  // Shared internal node with 2 surviving children: zero clones of V.
  let mut t: Radix<u8, UnsyncCountVal> = Radix::new();
  t.insert(b"a".as_slice(), cv(1));
  t.insert(b"ab".as_slice(), cv(2));
  t.insert(b"ac".as_slice(), cv(3));
  t.insert(b"b".as_slice(), cv(4));
  let snap = t.clone();

  // Missing keys on shared trie preserve sharing and clone nothing.
  assert!(!t.delete_exact(b"".as_slice()));
  assert!(!t.delete_exact(b"z".as_slice()));
  assert!(!t.delete_exact(b"ax".as_slice()));
  assert!(Link::ptr_eq(
    &snap.edge_child(&b'a').unwrap(),
    &t.edge_child(&b'a').unwrap()
  ));
  assert_eq!(clones.get(), 0);

  assert!(t.delete_exact(b"a".as_slice()));
  assert!(t.get(b"a".as_slice()).is_none());
  assert_eq!(t.get(b"ab".as_slice()).unwrap().val, 2);
  assert_eq!(t.get(b"ac".as_slice()).unwrap().val, 3);
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert!(t.is_canonical());
  assert_eq!(snap.get(b"a".as_slice()).unwrap().val, 1);
  assert_eq!(clones.get(), 0);

  // Deleting an already-valueless split node returns false and keeps sharing.
  let snap2 = t.clone();
  assert!(!t.delete_exact(b"a".as_slice()));
  assert!(Link::ptr_eq(
    &snap2.edge_child(&b'a').unwrap(),
    &t.edge_child(&b'a').unwrap()
  ));
  assert_eq!(clones.get(), 0);

  // Shared internal node with 1 surviving child: edge re-compresses with zero V clones.
  let mut t: Radix<u8, UnsyncCountVal> = Radix::new();
  t.insert(b"a".as_slice(), cv(1));
  t.insert(b"abc".as_slice(), cv(2));
  let snap_single = t.clone();
  assert!(t.delete_exact(b"a".as_slice()));
  assert!(t.get(b"a".as_slice()).is_none());
  assert_eq!(t.get(b"abc".as_slice()).unwrap().val, 2);
  assert_eq!(t.len(), 1);
  assert_eq!(t.root_child_count(), 1);
  assert!(t.is_canonical());
  assert_eq!(snap_single.get(b"a".as_slice()).unwrap().val, 1);
  assert_eq!(clones.get(), 0);

  // Unique merge moves labels with zero C clones and zero V clones.
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1, 2]), ValBomb(10));
  t.insert(&key(&[1, 2, 3]), ValBomb(20));
  KEY_FUSE.with(|c| c.set(Some(0)));
  VAL_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.delete_exact(key(&[1, 2]).as_slice())));
  KEY_FUSE.with(|c| c.set(None));
  VAL_FUSE.with(|c| c.set(None));
  assert_eq!(r.ok(), Some(true));
  assert_eq!(t.len(), 1);
  assert_eq!(t.root_child_count(), 1);
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(20)));
  assert!(t.is_canonical());
}

#[test]
fn delete_exact_panic_in_make_mut_keeps_len() {
  let mut t: Radix<KeyBomb, ValBomb> = Radix::new();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 2, 3]), ValBomb(3));
  let snap = t.clone();

  VAL_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.delete_exact(key(&[1, 2]).as_slice())));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r.is_err());
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));

  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.delete_exact(key(&[1, 2, 3]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err());
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(3)));
  drop(snap);
}

#[test]
fn upsert_with_panic_safety_and_branches_on_unsync() {
  let mut t: Trie = Radix::new();
  t.upsert_with(b"alpha".as_slice(), |_| Some(1));
  t.upsert_with(b"alpine".as_slice(), |_| Some(2));
  t.upsert_with(b"beta".as_slice(), |_| Some(3));
  t.upsert_with(b"alp".as_slice(), |_| Some(4));
  t.upsert_with(b"be".as_slice(), |_| Some(5));
  t.upsert_with(b"bale".as_slice(), |_| Some(6));
  t.upsert_with(b"alx".as_slice(), |_| None);
  assert_eq!(t.len(), 6);
  assert!(t.is_canonical());

  // The callback has had a copy of the number, so its panic changes nothing.
  let before = t.clone();
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.upsert_with(b"alp".as_slice(), |_| panic!("boom"));
  }));
  assert!(r.is_err());
  assert!(t.iter().eq(before.iter()));
  assert_eq!(t.len(), before.len());
  assert!(t.is_canonical());

  // Of another type it has had the value itself. Its panic removes the entry cleanly,
  // keeping canonical shape and len.
  let mut t: Radix<u8, String> = Radix::new();
  for (key, value) in &before {
    t.insert(&key, std::format!("{value}"));
  }
  let r = catch_unwind(AssertUnwindSafe(|| {
    t.upsert_with(b"alp".as_slice(), |_| panic!("boom"));
  }));
  assert!(r.is_err());
  assert_eq!(t.len(), 5);
  assert_eq!(t.count_values(), 5);
  assert!(t.is_canonical());

  let r = catch_unwind(AssertUnwindSafe(|| {
    t.upsert_with(b"alpha".as_slice(), |_| panic!("boom"));
  }));
  assert!(r.is_err());
  assert_eq!(t.len(), 4);
  assert_eq!(t.count_values(), 4);
  assert!(t.is_canonical());
  assert_eq!(t.minimum(), Some((bytes(b"alpine"), &String::from("2"))));
}

#[test]
fn wide_node_firsts_index_insert_upsert_remove_and_delete_exact() {
  // More than 8 edges, so that the node gets an index: it is built, grows, is searched
  // by keys and by stored components, is copied, shrinks, and goes again with 8 edges.
  let mut t: Trie = Radix::new();
  for idx in 0u8..10 {
    let k = [b'a' + idx, b'0'];
    assert_eq!(t.insert(k.as_slice(), u32::from(idx)), None);
    assert!(t.is_canonical());
  }
  // Cross further via upsert_with.
  for idx in 10u8..12 {
    let k = [b'a' + idx, b'0'];
    t.upsert_with(k.as_slice(), |old| {
      assert!(old.is_none());
      Some(u32::from(idx))
    });
    assert!(t.is_canonical());
  }
  assert_eq!(t.len(), 12);
  assert_eq!(t.root_child_count(), 12);

  // Searches by keys (get) and by stored components (range, both ways).
  for idx in 0u8..12 {
    let k = [b'a' + idx, b'0'];
    assert_eq!(t.get(k.as_slice()), Some(&u32::from(idx)));
  }
  let mid_fwd: Vec<u32> = t
    .range::<[u8], _>((
      Bound::Included(b"d0".as_slice()),
      Bound::Included(b"i0".as_slice()),
    ))
    .map(|(_, v)| *v)
    .collect();
  assert_eq!(mid_fwd, vec![3, 4, 5, 6, 7, 8]);
  let mid_rev: Vec<u32> = t
    .range::<[u8], _>((
      Bound::Included(b"d0".as_slice()),
      Bound::Included(b"i0".as_slice()),
    ))
    .rev()
    .map(|(_, v)| *v)
    .collect();
  assert_eq!(mid_rev, vec![8, 7, 6, 5, 4, 3]);

  // The snapshot shares the wide root, so the next edit copies the index.
  let snap = t.clone();

  // Remove while staying > 8 children.
  assert!(t.delete_exact(b"a0".as_slice())); // 12 -> 11
  assert!(t.is_canonical());
  t.upsert_with(b"b0".as_slice(), |old| {
    assert_eq!(old, Some(1));
    None
  }); // 11 -> 10
  assert!(t.is_canonical());
  assert_eq!(t.remove(b"c0".as_slice()), Some(2)); // 10 -> 9
  assert!(t.is_canonical());
  assert_eq!(t.delete_prefix(b"d0".as_slice()), 1); // 9 -> 8, without an index
  assert!(t.is_canonical());
  assert_eq!(t.len(), 8);
  assert_eq!(t.count_values(), 8);

  // Snapshot remains completely untouched with all 12 entries.
  assert_eq!(snap.len(), 12);
  assert!(snap.is_canonical());
  for idx in 0u8..12 {
    let k = [b'a' + idx, b'0'];
    assert_eq!(snap.get(k.as_slice()), Some(&u32::from(idx)));
  }
}

struct CellKey(Vec<Cell<u8>>);

impl RadixKey for CellKey {
  type Component<'a>
    = &'a Cell<u8>
  where
    Self: 'a;
  type Stored = u8;
  type Iter<'a>
    = core::slice::Iter<'a, Cell<u8>>
  where
    Self: 'a;

  fn components(&self) -> Self::Iter<'_> {
    self.0.iter()
  }

  fn to_stored(c: Self::Component<'_>) -> Self::Stored {
    c.get()
  }

  fn compare(owned: &Self::Stored, walked: Self::Component<'_>) -> core::cmp::Ordering {
    owned.cmp(&walked.get())
  }
}

#[test]
fn upsert_with_snapshots_key_before_callback_mutation_on_unsync() {
  // Missing-edge insertion with Cell-backed query mutated from [2] to [0].
  let mut t: Trie = Radix::new();
  t.insert([1u8].as_slice(), 10);
  t.insert([3u8].as_slice(), 30);
  let q = CellKey(vec![Cell::new(2)]);
  t.upsert_with(&q, |old| {
    assert!(old.is_none());
    q.0[0].set(0);
    Some(20)
  });
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert!(t.is_canonical());
  assert_eq!(t.get([1u8].as_slice()), Some(&10));
  assert_eq!(t.get([2u8].as_slice()), Some(&20));
  assert_eq!(t.get([3u8].as_slice()), Some(&30));
  assert_eq!(t.get([0u8].as_slice()), None);
  assert_eq!(t.values().copied().collect::<Vec<_>>(), vec![10, 20, 30]);

  // Divergent mid-edge split with Cell-backed query mutated from [1, 4] to [1, 2].
  let mut t2: Trie = Radix::new();
  t2.insert([1u8, 2, 3].as_slice(), 100);
  let q_split = CellKey(vec![Cell::new(1), Cell::new(4)]);
  t2.upsert_with(&q_split, |old| {
    assert!(old.is_none());
    q_split.0[1].set(2);
    Some(200)
  });
  assert_eq!(t2.len(), 2);
  assert_eq!(t2.count_values(), 2);
  assert!(t2.is_canonical());
  assert_eq!(t2.get([1u8, 2, 3].as_slice()), Some(&100));
  assert_eq!(t2.get([1u8, 4].as_slice()), Some(&200));
  assert_eq!(t2.get([1u8, 2].as_slice()), None);
  assert_eq!(t2.values().copied().collect::<Vec<_>>(), vec![100, 200]);
}

#[derive(Debug)]
struct AliasedCellComp(std::rc::Rc<Cell<u8>>);

impl AliasedCellComp {
  fn new(v: u8) -> Self {
    Self(std::rc::Rc::new(Cell::new(v)))
  }

  fn get(&self) -> u8 {
    self.0.get()
  }

  fn set(&self, v: u8) {
    self.0.set(v);
  }
}

impl Clone for AliasedCellComp {
  fn clone(&self) -> Self {
    Self(std::rc::Rc::clone(&self.0))
  }
}

impl PartialEq for AliasedCellComp {
  fn eq(&self, other: &Self) -> bool {
    self.get() == other.get()
  }
}

impl Eq for AliasedCellComp {}

impl PartialOrd for AliasedCellComp {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for AliasedCellComp {
  fn cmp(&self, other: &Self) -> Ordering {
    self.get().cmp(&other.get())
  }
}

#[test]
fn upsert_with_rejects_aliased_owned_component_mutation_on_unsync() {
  // Missing-edge insertion with Rc<Cell<u8>> mutated past neighbor inside f(None).
  let mut t: Radix<AliasedCellComp, u32> = Radix::new();
  t.insert([AliasedCellComp::new(10)].as_slice(), 1);
  t.insert([AliasedCellComp::new(30)].as_slice(), 3);
  let snap = t.clone();

  for mutated in [40u8, 5, 10, 30] {
    let fresh = AliasedCellComp::new(20);
    let key = [fresh.clone()];
    let res = catch_unwind(AssertUnwindSafe(|| {
      t.upsert_with(key.as_slice(), |old| {
        assert!(old.is_none());
        fresh.set(mutated);
        Some(2)
      });
    }));
    assert!(res.is_err());
    assert_eq!(t.len(), 2);
    assert_eq!(t.count_values(), 2);
    assert!(t.is_canonical());
    assert_eq!(t.get([AliasedCellComp::new(10)].as_slice()), Some(&1));
    assert_eq!(t.get([AliasedCellComp::new(30)].as_slice()), Some(&3));
    assert_eq!(t.values().copied().collect::<Vec<_>>(), vec![1, 3]);
  }
  drop(snap);

  // Divergent mid-edge split with Rc<Cell<u8>> mutated to match tail[0].
  let mut t2: Radix<AliasedCellComp, u32> = Radix::new();
  t2.insert(
    [AliasedCellComp::new(1), AliasedCellComp::new(3)].as_slice(),
    100,
  );
  let fresh_c2 = AliasedCellComp::new(2);
  let split_key = [AliasedCellComp::new(1), fresh_c2.clone()];
  let res = catch_unwind(AssertUnwindSafe(|| {
    t2.upsert_with(split_key.as_slice(), |old| {
      assert!(old.is_none());
      fresh_c2.set(3);
      Some(200)
    });
  }));
  assert!(res.is_err());
  assert_eq!(t2.len(), 1);
  assert_eq!(t2.count_values(), 1);
  assert!(t2.is_canonical());
  assert_eq!(
    t2.get([AliasedCellComp::new(1), AliasedCellComp::new(3)].as_slice()),
    Some(&100)
  );
  assert_eq!(
    t2.get([AliasedCellComp::new(1), AliasedCellComp::new(2)].as_slice()),
    None
  );
}

// ----- iterator supertraits, completeness, and double-ended coverage -------

/// Helper verifying `size_hint()` soundness: `lo <= actual <= hi`.
fn assert_size_hint_valid<I: Iterator>(iter: &I, actual_remaining: usize) {
  let (lo, hi) = iter.size_hint();
  assert!(
    lo <= actual_remaining,
    "size_hint lower bound {lo} exceeded actual remaining {actual_remaining}"
  );
  let hi = hi.expect("iradix iterators always report an upper bound");
  assert!(
    actual_remaining <= hi,
    "size_hint upper bound {hi} underestimated actual remaining {actual_remaining}"
  );
}

#[test]
fn iterator_trait_bounds_are_minimal() {
  struct Opaque;

  fn assert_fused<T: core::iter::FusedIterator>(_: &T) {}
  fn assert_exact<T: ExactSizeIterator>(_: &T) {}
  fn assert_double_ended<T: DoubleEndedIterator>(_: &T) {}
  fn assert_debug<T: core::fmt::Debug>(_: &T) {}

  fn assert_send<T: Send>(_: &T) {}

  let _iter = |it: Iter<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
  };
  let _keys = |it: Keys<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
    assert_debug(&it);
  };
  let _values = |it: Values<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
  };
  let _range = |it: Range<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_double_ended(&it);
  };
  let _values_range = |it: ValuesRange<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_double_ended(&it);
  };
  let _desc = |it: Descendants<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_double_ended(&it);
  };
  // These two hold nothing of the trie but its values.
  let _anc = |it: Ancestors<'_, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
    assert_send(&it);
  };
  let _path = |it: PathEntries<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
    assert_send(&it);
  };
}

#[test]
fn ancestors_and_path_entries_supertraits() {
  let empty: Trie = Radix::new();
  let mut ea = empty.ancestors(b"abc".as_slice());
  assert_eq!(ea.len(), 0);
  assert_eq!(ea.size_hint(), (0, Some(0)));
  assert!(ea.clone().collect::<Vec<_>>().is_empty());
  assert_eq!(ea.next(), None);
  assert_eq!(ea.next_back(), None);
  let zero = 0usize;
  assert_eq!(ea.nth(zero), None);
  assert_eq!(ea.nth(usize::MAX), None);
  assert_eq!(ea.nth_back(zero), None);
  assert_eq!(ea.nth_back(usize::MAX), None);
  assert_eq!(ea.clone().count(), 0);
  assert_eq!(ea.clone().last(), None);
  assert_eq!(ea.clone().fold(7u32, |a, &v| a * 10 + v), 7);
  assert_eq!(ea.rfold(7u32, |a, &v| a * 10 + v), 7);

  let mut ep = empty.walk_path(b"abc".as_slice());
  assert_eq!(ep.len(), 0);
  assert_eq!(ep.size_hint(), (0, Some(0)));
  assert!(ep.clone().collect::<Vec<_>>().is_empty());
  assert_eq!(ep.next(), None);
  assert_eq!(ep.next_back(), None);
  assert_eq!(ep.nth(usize::MAX), None);
  assert_eq!(ep.nth_back(usize::MAX), None);

  let mut t: Trie = Radix::new();
  t.insert(b"".as_slice(), 0);
  t.insert(b"a".as_slice(), 1);
  t.insert(b"ab".as_slice(), 2);
  t.insert(b"abc".as_slice(), 3);
  t.insert(b"abcd".as_slice(), 4);
  t.insert(b"abcde".as_slice(), 5);

  let mut anc = t.ancestors(b"abcdef".as_slice());
  assert_eq!(anc.len(), 6);
  assert_eq!(anc.size_hint(), (6, Some(6)));
  assert_eq!(
    anc.clone().collect::<Vec<_>>(),
    vec![&0, &1, &2, &3, &4, &5]
  );
  assert!(std::format!("{anc:?}").contains("Ancestors"));

  let mut anc_clone = anc.clone();
  assert_eq!(anc.next(), Some(&0));
  assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&1, &2, &3, &4, &5]);
  assert_eq!(anc.next_back(), Some(&5));
  assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&1, &2, &3, &4]);
  assert_eq!(anc.len(), 4);
  assert_eq!(
    anc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![1, 2, 3, 4]
  );
  assert_eq!(
    anc.clone().rfold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![4, 3, 2, 1]
  );
  assert_eq!(anc.clone().count(), 4);
  assert_eq!(anc.clone().last(), Some(&4));
  assert_eq!(anc.nth(1), Some(&2));
  assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&3, &4]);
  assert_eq!(anc.nth_back(1), Some(&3));
  assert!(anc.clone().collect::<Vec<_>>().is_empty());
  assert_eq!(anc.len(), 0);
  assert_eq!(anc.next(), None);
  assert_eq!(anc.next_back(), None);
  assert_eq!(anc.next(), None);

  // Clone stayed completely independent.
  assert_eq!(anc_clone.len(), 6);
  assert_eq!(anc_clone.nth(usize::MAX), None);
  assert_eq!(anc_clone.len(), 0);
  assert_eq!(anc_clone.next_back(), None);

  // PathEntries forward and reverse.
  let mut path = t.walk_path(b"abcdef".as_slice());
  assert_eq!(path.len(), 6);
  assert_eq!(path.size_hint(), (6, Some(6)));
  assert_eq!(
    path.clone().map(|(k, v)| (k, *v)).collect::<Vec<_>>(),
    vec![
      (bytes(b""), 0),
      (bytes(b"a"), 1),
      (bytes(b"ab"), 2),
      (bytes(b"abc"), 3),
      (bytes(b"abcd"), 4),
      (bytes(b"abcde"), 5),
    ]
  );
  assert!(std::format!("{path:?}").contains("PathEntries"));

  let mut path_clone = path.clone();
  assert_eq!(path.next(), Some((bytes(b""), &0)));
  assert_eq!(path.next_back(), Some((bytes(b"abcde"), &5)));
  assert_eq!(path.len(), 4);
  assert_eq!(
    path.clone().map(|(_, v)| *v).collect::<Vec<_>>(),
    vec![1, 2, 3, 4]
  );
  assert_eq!(
    path.clone().fold(Vec::new(), |mut a, (_, &v)| {
      a.push(v);
      a
    }),
    vec![1, 2, 3, 4]
  );
  assert_eq!(
    path.clone().rfold(Vec::new(), |mut a, (_, &v)| {
      a.push(v);
      a
    }),
    vec![4, 3, 2, 1]
  );
  assert_eq!(path.clone().count(), 4);
  assert_eq!(path.clone().last(), Some((bytes(b"abcd"), &4)));
  assert_eq!(path.nth(1), Some((bytes(b"ab"), &2)));
  assert_eq!(path.nth_back(1), Some((bytes(b"abc"), &3)));
  assert_eq!(path.len(), 0);
  assert!(path.clone().collect::<Vec<_>>().is_empty());
  assert_eq!(path.next(), None);
  assert_eq!(path.next_back(), None);

  assert_eq!(path_clone.len(), 6);
  assert_eq!(path_clone.nth_back(usize::MAX), None);
  assert_eq!(path_clone.len(), 0);

  let mut path_rev = t.walk_path(b"abcdef".as_slice()).rev();
  assert_eq!(path_rev.next(), Some((bytes(b"abcde"), &5)));
  assert_eq!(path_rev.next_back(), Some((bytes(b""), &0)));
  assert_eq!(path_rev.clone().count(), 4);
  assert_eq!(path_rev.next_back(), Some((bytes(b"a"), &1)));
}

#[test]
fn values_and_rev_values_exact_size_double_ended_and_exhaustive_interleaving() {
  // Empty trie (fresh and emptied-via-remove).
  let mut t: Trie = Radix::new();
  for pass in 0..2 {
    if pass == 1 {
      t.insert(b"k".as_slice(), 9);
      assert_eq!(t.remove(b"k".as_slice()), Some(9));
    }
    let mut vals = t.values();
    assert_eq!(vals.len(), 0);
    assert_eq!(vals.size_hint(), (0, Some(0)));
    assert_eq!(vals.clone().count(), 0);
    assert_eq!(vals.clone().last(), None);
    assert_eq!(vals.next(), None);
    assert_eq!(vals.next_back(), None);
    assert_eq!(vals.next(), None);
    assert_eq!(vals.clone().fold(1u32, |a, &v| a * 10 + v), 1);
    assert_eq!(vals.rfold(1u32, |a, &v| a * 10 + v), 1);

    let mut rvals = t.values().rev();
    assert_eq!(rvals.len(), 0);
    assert_eq!(rvals.size_hint(), (0, Some(0)));
    assert_eq!(rvals.clone().count(), 0);
    assert_eq!(rvals.next(), None);
    assert_eq!(rvals.next(), None);
    assert_eq!(rvals.fold(1u32, |a, &v| a * 10 + v), 1);

    // Empty-after-remove also keeps exact `(0, Some(0))` hints for subtree/range iterators.
    assert_eq!(
      t.descendants_inclusive(b"".as_slice()).size_hint(),
      (0, Some(0))
    );
    assert_eq!(t.descendants_inclusive(b"".as_slice()).next(), None);
    assert_eq!(t.iter().size_hint(), (0, Some(0)));
    assert_eq!(t.iter().next(), None);
    assert_eq!(t.iter().next_back(), None);
    assert_eq!(t.range::<[u8], _>(..).rev().size_hint(), (0, Some(0)));
    assert_eq!(t.walk_prefix(b"".as_slice()).size_hint(), (0, Some(0)));
    assert_eq!(t.walk_prefix(b"".as_slice()).next_back(), None);
  }

  // Exhaustively test all 2^n front/back interleavings for n = 1..=5.
  let all_keys: [(&[u8], u32); 5] = [(b"", 10), (b"a", 20), (b"ab", 30), (b"ac", 40), (b"b", 50)];
  for n in 1..=all_keys.len() {
    let mut trie: Trie = Radix::new();
    for &(k, v) in &all_keys[..n] {
      trie.insert(k, v);
    }
    let expected: Vec<u32> = all_keys[..n].iter().map(|&(_, v)| v).collect();

    assert!(std::format!("{:?}", trie.values()).contains("Values"));
    assert_eq!(trie.values().count(), n);
    assert_eq!(trie.values().rev().count(), n);
    assert_eq!(trie.values().last(), expected.last());
    assert_eq!(
      trie.values().rev().copied().collect::<Vec<_>>(),
      expected.iter().copied().rev().collect::<Vec<_>>()
    );
    assert_eq!(
      trie.values().rev().fold(Vec::new(), |mut a, &v| {
        a.push(v);
        a
      }),
      expected.iter().copied().rev().collect::<Vec<_>>()
    );

    for mask in 0u32..(1u32 << n) {
      let mut it = trie.values();
      let mut lo = 0usize;
      let mut hi = n;
      for step in 0..n {
        let rem = hi - lo;
        assert_eq!(it.len(), rem);
        assert_eq!(it.size_hint(), (rem, Some(rem)));
        assert_eq!(it.clone().count(), rem);
        assert_eq!(it.clone().last(), Some(&expected[hi - 1]));
        assert_eq!(
          it.clone().fold(Vec::new(), |mut a, &v| {
            a.push(v);
            a
          }),
          expected[lo..hi].to_vec()
        );
        assert_eq!(
          it.clone().rfold(Vec::new(), |mut a, &v| {
            a.push(v);
            a
          }),
          expected[lo..hi].iter().copied().rev().collect::<Vec<_>>()
        );

        let from_back = ((mask >> step) & 1) == 1;
        if from_back {
          hi -= 1;
          assert_eq!(it.next_back(), Some(&expected[hi]));
        } else {
          assert_eq!(it.next(), Some(&expected[lo]));
          lo += 1;
        }
      }
      assert_eq!(it.len(), 0);
      assert_eq!(it.size_hint(), (0, Some(0)));
      assert_eq!(it.next(), None);
      assert_eq!(it.next_back(), None);
      assert_eq!(it.next(), None);
      assert_eq!(it.clone().len(), 0);
    }
  }
}

#[test]
fn iter_keys_into_iterator_and_range_double_ended() {
  let mut trie: Trie = Radix::new();
  // Build a wide + multi-level trie (20 entries).
  for i in 0u8..12 {
    trie.insert(&[b'a' + i], u32::from(i));
  }
  trie.insert(b"".as_slice(), 100);
  trie.insert(b"aa".as_slice(), 101);
  trie.insert(b"ab".as_slice(), 102);
  trie.insert(b"abc".as_slice(), 103);
  trie.insert(b"abd".as_slice(), 104);
  trie.insert(b"ba".as_slice(), 105);
  trie.insert(b"bb".as_slice(), 106);
  trie.insert(b"bc".as_slice(), 107);

  let expected: Vec<(Vec<u8>, u32)> = trie.iter().map(|(k, &v)| (k, v)).collect();
  assert_eq!(expected.len(), trie.len());

  // `for (k, v) in &trie` (`IntoIterator`) matches `iter()`.
  let mut via_for = Vec::new();
  for (k, &v) in &trie {
    via_for.push((k, v));
  }
  assert_eq!(via_for, expected);

  // `keys()` forward, reverse, interleaved, fold/rfold, clone, debug, fused.
  let expected_keys: Vec<Vec<u8>> = expected.iter().map(|(k, _)| k.clone()).collect();
  assert_eq!(trie.keys().collect::<Vec<_>>(), expected_keys);
  assert_eq!(
    trie.keys().rev().collect::<Vec<_>>(),
    expected_keys.iter().cloned().rev().collect::<Vec<_>>()
  );
  assert_eq!(trie.keys().last(), expected_keys.last().cloned());
  assert!(std::format!("{:?}", trie.keys()).contains("Keys"));

  let mut kit = trie.keys();
  let mut lo = 0usize;
  let mut hi = expected_keys.len();
  let mut flip = false;
  while lo < hi {
    assert_size_hint_valid(&kit, hi - lo);
    let snap = kit.clone();
    assert_eq!(
      snap.fold(Vec::new(), |mut a, k| {
        a.push(k);
        a
      }),
      expected_keys[lo..hi].to_vec()
    );
    if flip {
      hi -= 1;
      assert_eq!(kit.next_back(), Some(expected_keys[hi].clone()));
    } else {
      assert_eq!(kit.next(), Some(expected_keys[lo].clone()));
      lo += 1;
    }
    flip = !flip;
  }
  assert_eq!(kit.size_hint(), (0, Some(0)));
  assert_eq!(kit.next(), None);
  assert_eq!(kit.next_back(), None);

  // `Range` from `walk_prefix`, `walk_prefix_strict`, `seek_lower_bound`, and bounded `range`.
  fn check_range<'a, I>(mut it: I, want: Vec<(Vec<u8>, u32)>)
  where
    I: DoubleEndedIterator<Item = (Vec<u8>, &'a u32)> + Clone + core::fmt::Debug,
  {
    let shown = std::format!("{it:?}");
    assert!(shown.starts_with("Iter([") || shown.starts_with("Range(["));
    assert_eq!(it.clone().map(|(k, &v)| (k, v)).collect::<Vec<_>>(), want);
    assert_eq!(
      it.clone().rev().map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
      want.iter().cloned().rev().collect::<Vec<_>>()
    );
    assert_eq!(
      it.clone().last().map(|(k, &v)| (k, v)),
      want.last().cloned()
    );

    let mut lo = 0usize;
    let mut hi = want.len();
    let mut step = 0usize;
    while lo < hi {
      assert_size_hint_valid(&it, hi - lo);
      assert_eq!(
        it.clone().fold(Vec::new(), |mut a, (k, &v)| {
          a.push((k, v));
          a
        }),
        want[lo..hi].to_vec()
      );
      assert_eq!(
        it.clone().rfold(Vec::new(), |mut a, (k, &v)| {
          a.push((k, v));
          a
        }),
        want[lo..hi].iter().cloned().rev().collect::<Vec<_>>()
      );
      if step % 3 == 1 {
        hi -= 1;
        assert_eq!(it.next_back().map(|(k, &v)| (k, v)), Some(want[hi].clone()));
      } else {
        assert_eq!(it.next().map(|(k, &v)| (k, v)), Some(want[lo].clone()));
        lo += 1;
      }
      step += 1;
    }
    assert_eq!(it.next(), None);
    assert_eq!(it.next_back(), None);
    assert_eq!(it.size_hint(), (0, Some(0)));
    assert_eq!(it.clone().fold(99usize, |a, _| a + 1), 99);
    assert_eq!(it.clone().rfold(99usize, |a, _| a + 1), 99);
  }

  check_range(trie.iter(), expected.clone());
  check_range(
    trie.walk_prefix(b"a".as_slice()),
    expected
      .iter()
      .filter(|(k, _)| k.starts_with(b"a"))
      .cloned()
      .collect(),
  );
  check_range(
    trie.walk_prefix_strict(b"a".as_slice()),
    expected
      .iter()
      .filter(|(k, _)| k.len() > 1 && k.starts_with(b"a"))
      .cloned()
      .collect(),
  );
  check_range(
    trie.seek_lower_bound(b"ab".as_slice()),
    expected
      .iter()
      .filter(|(k, _)| k.as_slice() >= b"ab".as_slice())
      .cloned()
      .collect(),
  );
  check_range(
    trie.range::<[u8], _>((
      Bound::Included(b"ab".as_slice()),
      Bound::Excluded(b"bc".as_slice()),
    )),
    expected
      .iter()
      .filter(|(k, _)| k.as_slice() >= b"ab".as_slice() && k.as_slice() < b"bc".as_slice())
      .cloned()
      .collect(),
  );
  // Inverted bounds yield empty and exact `(0, Some(0))` hint immediately.
  let inv = trie.range::<[u8], _>((
    Bound::Included(b"z".as_slice()),
    Bound::Included(b"a".as_slice()),
  ));
  assert_eq!(inv.size_hint(), (0, Some(0)));
  check_range(inv, Vec::new());

  // The same in reverse, and `Descendants`: size_hint, fold, clone, debug, fused.
  let inv_rev = trie
    .range::<[u8], _>((
      Bound::Included(b"z".as_slice()),
      Bound::Included(b"a".as_slice()),
    ))
    .rev();
  assert_eq!(inv_rev.size_hint(), (0, Some(0)));
  assert_eq!(inv_rev.clone().size_hint(), (0, Some(0)));
  assert_eq!(inv_rev.clone().next(), None);
  assert_eq!(inv_rev.clone().fold(42usize, |a, _| a + 1), 42);

  // Without a bound, and with a prefix.
  assert_eq!(
    trie
      .range::<[u8], _>(..)
      .rev()
      .fold(Vec::new(), |mut a, (k, &v)| {
        a.push((k, v));
        a
      }),
    expected.iter().cloned().rev().collect::<Vec<_>>()
  );
  assert_eq!(
    trie
      .walk_prefix(b"a".as_slice())
      .rev()
      .fold(Vec::new(), |mut a, (k, &v)| {
        a.push((k, v));
        a
      }),
    expected
      .iter()
      .filter(|(k, _)| k.starts_with(b"a"))
      .rev()
      .cloned()
      .collect::<Vec<_>>()
  );

  let mut rrange = trie
    .range::<[u8], _>((
      Bound::Excluded(b"a".as_slice()),
      Bound::Included(b"bb".as_slice()),
    ))
    .rev();
  let want_rev: Vec<(Vec<u8>, u32)> = expected
    .iter()
    .filter(|(k, _)| k.as_slice() > b"a".as_slice() && k.as_slice() <= b"bb".as_slice())
    .rev()
    .cloned()
    .collect();
  assert!(std::format!("{rrange:?}").contains("Range"));
  assert_eq!(
    rrange.clone().fold(Vec::new(), |mut a, (k, &v)| {
      a.push((k, v));
      a
    }),
    want_rev
  );
  for (idx, item) in want_rev.iter().enumerate() {
    assert_size_hint_valid(&rrange, want_rev.len() - idx);
    assert_eq!(rrange.next().map(|(k, &v)| (k, v)), Some(item.clone()));
  }
  assert_eq!(rrange.next(), None);
  assert_eq!(rrange.size_hint(), (0, Some(0)));
  assert_eq!(rrange.next(), None);
  assert_eq!(rrange.clone().next(), None);
  assert_eq!(rrange.clone().fold(42usize, |a, _| a + 1), 42);

  let mut desc = trie.descendants(b"a".as_slice());
  let want_desc: Vec<u32> = expected
    .iter()
    .filter(|(k, _)| k.len() > 1 && k.starts_with(b"a"))
    .map(|(_, v)| *v)
    .collect();
  assert!(std::format!("{desc:?}").contains("Descendants"));
  assert_eq!(
    desc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    want_desc
  );
  for (idx, &v) in want_desc.iter().enumerate() {
    assert_size_hint_valid(&desc, want_desc.len() - idx);
    assert_eq!(desc.next(), Some(&v));
  }
  assert_eq!(desc.next(), None);
  assert_eq!(desc.size_hint(), (0, Some(0)));
  assert_eq!(desc.next(), None);

  let mut rdesc = trie.descendants(b"a".as_slice()).rev();
  let want_rdesc: Vec<u32> = want_desc.iter().copied().rev().collect();
  assert_eq!(
    rdesc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    want_rdesc
  );
  for (idx, &v) in want_rdesc.iter().enumerate() {
    assert_size_hint_valid(&rdesc, want_rdesc.len() - idx);
    assert_eq!(rdesc.next(), Some(&v));
  }
  assert_eq!(rdesc.next(), None);
  assert_eq!(rdesc.size_hint(), (0, Some(0)));
  assert_eq!(rdesc.next(), None);
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn double_ended_values_and_range_match_model(
    entries in prop::collection::vec((key_strategy(), 0u32..1000), 0..if cfg!(miri) { 10 } else { 32 }),
    lo_k in key_strategy(),
    hi_k in key_strategy(),
    lo_kind in 0u8..3,
    hi_kind in 0u8..3,
    prefix in key_strategy(),
    directions in prop::collection::vec(any::<bool>(), 0..40),
  ) {
    let mut trie: Trie = Radix::new();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    for (k, v) in entries {
      trie.insert(&k, v);
      model.insert(k, v);
    }

    // Interleaved Values vs BTreeMap::values.
    let mut tv = trie.values();
    let mut mv = model.values();
    for &back in &directions {
      prop_assert_eq!(tv.len(), mv.len());
      prop_assert_eq!(tv.size_hint(), mv.size_hint());
      if back {
        prop_assert_eq!(tv.next_back(), mv.next_back());
      } else {
        prop_assert_eq!(tv.next(), mv.next());
      }
    }
    prop_assert_eq!(tv.clone().copied().collect::<Vec<_>>(), mv.clone().copied().collect::<Vec<_>>());
    prop_assert_eq!(tv.clone().rev().copied().collect::<Vec<_>>(), mv.clone().rev().copied().collect::<Vec<_>>());
    prop_assert_eq!(tv.count(), mv.count());

    // Interleaved bounded Range vs reference model.
    let lo = match lo_kind {
      0 => Bound::Unbounded,
      1 => Bound::Included(lo_k.as_slice()),
      _ => Bound::Excluded(lo_k.as_slice()),
    };
    let hi = match hi_kind {
      0 => Bound::Unbounded,
      1 => Bound::Included(hi_k.as_slice()),
      _ => Bound::Excluded(hi_k.as_slice()),
    };
    let expected: Vec<(Vec<u8>, u32)> = model
      .iter()
      .filter(|(k, _)| {
        let k = k.as_slice();
        let lo_ok = match lo {
          Bound::Unbounded => true,
          Bound::Included(b) => k >= b,
          Bound::Excluded(b) => k > b,
        };
        let hi_ok = match hi {
          Bound::Unbounded => true,
          Bound::Included(b) => k <= b,
          Bound::Excluded(b) => k < b,
        };
        lo_ok && hi_ok
      })
      .map(|(k, &v)| (k.clone(), v))
      .collect();

    let mut tr = trie.range::<[u8], _>((lo, hi));
    let mut mr = expected.iter().cloned();
    for &back in &directions {
      let rem = mr.len();
      let (hint_lo, hint_hi) = tr.size_hint();
      prop_assert!(hint_lo <= rem);
      prop_assert!(rem <= hint_hi.unwrap());
      if back {
        prop_assert_eq!(tr.next_back().map(|(k, &v)| (k, v)), mr.next_back());
      } else {
        prop_assert_eq!(tr.next().map(|(k, &v)| (k, v)), mr.next());
      }
    }
    prop_assert_eq!(
      tr.clone().map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
      mr.clone().collect::<Vec<_>>()
    );
    prop_assert_eq!(
      tr.rev().map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
      mr.rev().collect::<Vec<_>>()
    );

    // Interleaved walk_prefix & walk_prefix_strict.
    for inclusive in [true, false] {
      let want_pref: Vec<(Vec<u8>, u32)> = model
        .iter()
        .filter(|(k, _)| {
          k.starts_with(&prefix) && (inclusive || k.len() > prefix.len())
        })
        .map(|(k, &v)| (k.clone(), v))
        .collect();
      let mut tp = if inclusive {
        trie.walk_prefix(prefix.as_slice())
      } else {
        trie.walk_prefix_strict(prefix.as_slice())
      };
      let mut mp = want_pref.iter().cloned();
      for &back in &directions {
        let rem = mp.len();
        let (hint_lo, hint_hi) = tp.size_hint();
        prop_assert!(hint_lo <= rem);
        prop_assert!(rem <= hint_hi.unwrap());
        if back {
          prop_assert_eq!(tp.next_back().map(|(k, &v)| (k, v)), mp.next_back());
        } else {
          prop_assert_eq!(tp.next().map(|(k, &v)| (k, v)), mp.next());
        }
      }
      prop_assert_eq!(
        tp.map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
        mp.collect::<Vec<_>>()
      );
    }

    // The same in reverse.
    let mut rrange = trie.range::<[u8], _>((lo, hi)).rev();
    for (idx, want) in expected.iter().rev().cloned().enumerate() {
      let rem = expected.len() - idx;
      let (hint_lo, hint_hi) = rrange.size_hint();
      prop_assert!(hint_lo <= rem);
      prop_assert!(rem <= hint_hi.unwrap());
      prop_assert_eq!(rrange.next().map(|(k, &v)| (k, v)), Some(want));
    }
    prop_assert_eq!(rrange.next(), None);
    prop_assert_eq!(rrange.size_hint(), (0, Some(0)));
  }
}

// ----- proptest: strings vs a BTreeMap ------------------------------------

fn text() -> impl Strategy<Value = String> {
  let letters = prop::sample::select(vec!['a', 'é', 'è', '漢', '😀']);
  prop::collection::vec(letters, 0..6).prop_map(|letters| letters.into_iter().collect())
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn strings_are_in_the_order_of_str(
    entries in prop::collection::vec((text(), any::<u32>()), 0..if cfg!(miri) { 8 } else { 40 }),
    removed in prop::collection::vec(text(), 0..10),
    from in text(),
    to in text(),
  ) {
    let mut trie: Radix<Utf8, u32> = Radix::new();
    let mut model = BTreeMap::new();
    for (key, value) in entries {
      prop_assert_eq!(trie.insert(&key, value), model.insert(key, value));
    }
    for key in &removed {
      prop_assert_eq!(trie.remove(key), model.remove(key));
    }
    prop_assert!(trie.is_canonical());
    prop_assert!(trie.iter().eq(model.iter().map(|(key, value)| (key.clone(), value))));
    let prefixed = model.iter().filter(|(key, _)| key.starts_with(&from));
    prop_assert!(trie.walk_prefix(&from).map(|(key, _)| key).eq(prefixed.map(|(key, _)| key.clone())));
    let ancestor = model.iter().rev().find(|(key, _)| from.starts_with(key.as_str()));
    prop_assert_eq!(trie.get_ancestor(&from), ancestor.map(|(_, value)| value));
    if from <= to {
      let expected = model.range(from.clone()..to.clone()).map(|(key, value)| (key.clone(), value));
      prop_assert!(trie.range(from..to).eq(expected));
    }
  }
}

#[test]
fn snapshot_isolation_wide_table_long_labels_and_boxed_values() {
  let mut trie: Radix<u8, Box<u64>> = Radix::new();
  let mut model: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
  trie.insert(b"".as_slice(), Box::new(0));
  model.insert(Vec::new(), 0);
  for i in 0u8..22 {
    let mut k = vec![i; 19];
    k.push(b'a');
    trie.insert(&k, Box::new(u64::from(i) + 1));
    model.insert(k, u64::from(i) + 1);
  }
  let mut nested = vec![4u8; 19];
  nested.extend_from_slice(b"a/nested-long-label-suffix");
  trie.insert(&nested, Box::new(400));
  model.insert(nested.clone(), 400);

  let snap0 = trie.clone();

  // Mutate across 22 -> 17 -> 16 -> 15 (table -> list) and join long labels.
  for i in 15u8..22 {
    let mut k = vec![i; 19];
    k.push(b'a');
    assert_eq!(trie.remove(&k), Some(Box::new(u64::from(i) + 1)));
  }
  let mut k4 = vec![4u8; 19];
  k4.push(b'a');
  assert!(trie.delete_exact(&k4));
  let snap1 = trie.clone();
  let snap1_entries: Vec<(Vec<u8>, u64)> = snap1.iter().map(|(k, v)| (k, **v)).collect();

  // Re-grow past 16 edges, clear_edges via remove_descendants, then re-insert.
  for i in 15u8..24 {
    trie.insert(&[i], Box::new(1000 + u64::from(i)));
  }
  let snap2 = trie.clone();
  let snap2_entries: Vec<(Vec<u8>, u64)> = snap2.iter().map(|(k, v)| (k, **v)).collect();
  assert!(trie.remove_descendants(b"".as_slice()) >= 20);
  assert_eq!(trie.len(), 1);
  for i in 0u8..20 {
    assert_eq!(trie.insert(&[i], Box::new(2000 + u64::from(i))), None);
  }
  assert_eq!(trie.len(), 21);
  assert!(trie.is_canonical());

  // All earlier snapshots stay bit-for-bit unchanged across every key length.
  assert!(snap0.is_canonical());
  assert!(snap0.iter().map(|(k, v)| (k, **v)).eq(model.into_iter()));
  assert!(snap1.is_canonical());
  assert!(snap1.iter().map(|(k, v)| (k, **v)).eq(snap1_entries));
  assert!(snap2.is_canonical());
  assert!(snap2.iter().map(|(k, v)| (k, **v)).eq(snap2_entries));

  // Non-byte component with Drop (`String`) snapshot isolation.
  let mut seg: Radix<String, Box<u32>> = Radix::new();
  for i in 0u32..10 {
    let k = [
      String::from("ns"),
      std::format!("k{i:02}"),
      String::from("leaf"),
    ];
    seg.insert(&k, Box::new(i));
  }
  let seg_snap = seg.clone();
  let seg_before: Vec<(Vec<String>, u32)> = seg_snap.iter().map(|(k, v)| (k, **v)).collect();
  assert_eq!(
    seg.delete_prefix(&[String::from("ns"), String::from("k03")]),
    1
  );
  seg.upsert_with(
    &[
      String::from("ns"),
      String::from("k05"),
      String::from("leaf"),
    ],
    |old| old.map(|v| Box::new(*v + 100)),
  );
  assert!(seg.is_canonical() && seg_snap.is_canonical());
  assert!(seg_snap.iter().map(|(k, v)| (k, **v)).eq(seg_before));
}
