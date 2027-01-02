//! What two versions have in common.

use super::teardown::{deep, on_a_small_stack};
use crate::{
  node::{ArcKind, RcKind, count::Counter},
  sync, unsync,
};
use core::{cell::Cell, cmp::Ordering, fmt::Debug};
use proptest::prelude::*;
use std::{boxed::Box, collections::BTreeMap, sync::Arc, vec, vec::Vec};

type Trie<V> = unsync::Radix<u8, V>;
type Entries<V> = BTreeMap<Vec<u8>, V>;

/// The marks that are called, in their order.
fn changed<V>(new: &Trie<V>, old: &Trie<V>, marks: &Trie<Vec<u8>>) -> Vec<Vec<u8>> {
  let mut called = vec![];
  new.for_each_changed(old, marks, |key| called.push(key.clone()));
  called.sort();
  called
}

#[derive(Clone, Copy, Debug)]
enum Edit {
  Insert,
  Toggle,
  DeleteExact,
  DeletePrefix,
  RemoveDescendants,
}

impl Edit {
  fn make<V: Clone>(self, trie: &mut Trie<V>, entries: &mut Entries<V>, key: &[u8], value: V) {
    match self {
      Self::Insert => {
        trie.insert(key, value.clone());
        entries.insert(key.to_vec(), value);
      }
      Self::Toggle => {
        trie.upsert_with(key, |old| old.is_none().then(|| value.clone()));
        if entries.remove(key).is_none() {
          entries.insert(key.to_vec(), value);
        }
      }
      Self::DeleteExact => {
        trie.delete_exact(key);
        entries.remove(key);
      }
      Self::DeletePrefix => {
        trie.delete_prefix(key);
        entries.retain(|other, _| !other.starts_with(key));
      }
      Self::RemoveDescendants => {
        trie.remove_descendants(key);
        entries.retain(|other, _| other == key || !other.starts_with(key));
      }
    }
  }

  /// Whether this edit at `key` can change something at `prefix` or below.
  fn touches(self, key: &[u8], prefix: &[u8]) -> bool {
    let is_bulk = matches!(self, Self::DeletePrefix | Self::RemoveDescendants);
    key.starts_with(prefix) || is_bulk && prefix.starts_with(key)
  }
}

/// What the test asks for: the keys, the edits of the new version, and the marks.
type Case = (Vec<Vec<u8>>, Vec<(Edit, Vec<u8>)>, Vec<Vec<u8>>);

fn case() -> impl Strategy<Value = Case> {
  let key = || prop::collection::vec(0u8..3, 0..5);
  let edit = prop::sample::select(vec![
    Edit::Insert,
    Edit::Toggle,
    Edit::DeleteExact,
    Edit::DeletePrefix,
    Edit::RemoveDescendants,
  ]);
  (
    prop::collection::vec(key(), 0..12),
    prop::collection::vec((edit, key()), 0..4),
    prop::collection::vec(key(), 0..12),
  )
}

fn check<V: Clone + PartialEq + Debug>((keys, edits, marks): Case, value: impl Fn(usize) -> V) {
  let (mut old, mut before) = (Trie::new(), Entries::new());
  for (n, key) in keys.iter().enumerate() {
    Edit::Insert.make(&mut old, &mut before, key, value(n));
  }
  let (mut new, mut after) = (old.clone(), before.clone());
  for (n, (edit, key)) in edits.iter().enumerate() {
    edit.make(&mut new, &mut after, key, value(100 + n));
  }

  let below = |entries: &Entries<V>, prefix: &[u8]| -> Entries<V> {
    let below = entries.iter().filter(|(key, _)| key.starts_with(prefix));
    below
      .map(|(key, value)| (key.clone(), value.clone()))
      .collect()
  };
  let edited = edits.iter().map(|(_, key)| key);
  for prefix in keys.iter().chain(edited).chain(&marks) {
    let is_shared = new.shares_prefix(&old, prefix);
    assert_eq!(old.shares_prefix(&new, prefix), is_shared);
    if is_shared {
      assert_eq!(below(&before, prefix), below(&after, prefix));
    } else {
      assert!(
        edits.iter().any(|(edit, key)| edit.touches(key, prefix)),
        "{prefix:?}"
      );
    }
  }

  let marks: Trie<Vec<u8>> = marks.into_iter().map(|key| (key.clone(), key)).collect();
  let expected = marks.keys().filter(|key| !new.shares_prefix(&old, key));
  assert_eq!(changed(&new, &old, &marks), expected.collect::<Vec<_>>());
}

proptest! {
  #![proptest_config(ProptestConfig {
    cases: if cfg!(miri) { 8 } else { 4 * ProptestConfig::default().cases },
    ..ProptestConfig::default()
  })]

  #[test]
  fn versions_share_what_no_edit_has_touched(case in case()) {
    check(case.clone(), |n| n);
    check(case, Box::new);
  }

  /// The value alone does not tell two entries apart.
  #[test]
  fn equal_values_at_other_keys_are_not_the_same(case in case()) {
    check(case.clone(), |_| 7u32);
    check(case.clone(), |_| ());
    check(case, |_| Box::new(7u32));
  }
}

/// Twenty entries below one node. Only the one that was written is another one.
#[test]
fn a_change_beside_an_entry_does_not_touch_it() {
  fn check<V: Clone>(value: impl Fn(u8) -> V) {
    let mut old = Trie::new();
    let mut marks = Trie::new();
    for n in 0..20 {
      old.insert(&[9, n, n], value(n));
      marks.insert(&[9, n, n], vec![9, n, n]);
    }
    let mut new = old.clone();
    new.insert(&[9, 5, 5], value(50));
    for n in 0..20 {
      assert_eq!(new.shares_prefix(&old, &[9, n, n]), n != 5);
      assert_eq!(new.shares_prefix(&old, &[9, n]), n != 5);
    }
    assert!(!new.shares_prefix(&old, &[9]));
    assert_eq!(changed(&new, &old, &marks), [[9, 5, 5]]);
    new.remove(&[9, 5, 5]);
    assert_eq!(changed(&new, &old, &marks), [[9, 5, 5]]);
  }
  check(u64::from);
  check(Arc::new);
}

#[test]
fn only_a_common_past_makes_nodes_the_same() {
  let build = || {
    let mut trie = Trie::new();
    for (n, key) in ["ab", "abc", "abd", "x"].iter().enumerate() {
      trie.insert(key.as_bytes(), n);
    }
    trie
  };
  let (old, other) = (build(), build());
  let same = old.clone();
  assert!(old.ptr_eq(&same) && !old.ptr_eq(&other));
  assert!(same.shares_prefix(&old, b""));
  // Equal content in other nodes, and a number that has no node.
  assert!(!other.shares_prefix(&old, b"a") && !other.shares_prefix(&old, b"ab"));
  assert!(other.shares_prefix(&old, b"x") && other.shares_prefix(&old, b"abc"));
  // Nothing in both.
  assert!(other.shares_prefix(&old, b"xy") && other.shares_prefix(&old, b"abe"));
  assert!(other.shares_prefix(&old, b"b"));

  // A version that comes back.
  let mut new = old.clone();
  new.insert(b"y", 9);
  assert!(!new.ptr_eq(&old));
  new = same;
  assert!(new.ptr_eq(&old));

  // All empty tries are the same, whatever they held before.
  let (empty, mut emptied) = (Trie::<usize>::new(), old.clone());
  emptied.delete_prefix(b"");
  assert!(empty.ptr_eq(&emptied) && emptied.shares_prefix(&empty, b"a"));
  assert!(!old.ptr_eq(&empty) && !empty.ptr_eq(&old));
  assert!(!old.shares_prefix(&empty, b"a") && empty.shares_prefix(&old, b"b"));
  let mut marks = Trie::new();
  for key in ["", "a", "abc", "b", "xy"] {
    marks.insert(key.as_bytes(), key.as_bytes().to_vec());
  }
  assert!(changed(&empty, &emptied, &marks).is_empty());
  assert_eq!(
    changed(&old, &empty, &marks),
    [b"".as_slice(), b"a", b"abc"]
  );
  assert_eq!(changed(&empty, &old, &marks), changed(&old, &empty, &marks));
  assert!(changed(&old, &empty, &Trie::new()).is_empty());
}

/// A NaN is not equal to itself, but its bits are.
#[test]
fn values_are_compared_by_their_bits() {
  let mut old = Trie::new();
  old.insert(b"nan", f64::NAN);
  old.insert(b"zero", 0.0);
  let mut new = old.clone();
  new.insert(b"nan", f64::NAN);
  new.insert(b"zero", -0.0);
  assert!(new.shares_prefix(&old, b"nan"));
  assert!(!new.shares_prefix(&old, b"zero"));
}

thread_local! {
  static COMPARISONS: Cell<usize> = const { Cell::new(0) };
}

/// Counts how often it is compared for its order.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Counted(u32);

impl PartialOrd for Counted {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for Counted {
  fn cmp(&self, other: &Self) -> Ordering {
    COMPARISONS.set(COMPARISONS.get() + 1);
    self.0.cmp(&other.0)
  }
}

#[test]
fn the_work_grows_with_the_changes_and_not_with_the_marks() {
  let side = if cfg!(miri) { 10 } else { 100 };
  let mut old = unsync::Radix::new();
  let mut marks = unsync::Radix::new();
  for n in 0..side * side {
    let key = [Counted(n / side), Counted(n % side)];
    old.insert(&key, n);
    marks.insert(&key, n);
  }
  let mut new = old.clone();
  new.insert(&[Counted(side / 2), Counted(3)], 0);

  COMPARISONS.set(0);
  let mut called = vec![];
  new.for_each_changed(&old, &marks, |&mark| called.push(mark));
  assert_eq!(called, [side / 2 * side + 3]);
  let comparisons = COMPARISONS.get();
  assert!(comparisons < 50, "{comparisons} comparisons");
}

#[test]
fn a_comparison_does_not_need_stack_for_the_depth() {
  fn check<P: Counter>() {
    let depth = if cfg!(miri) { 60 } else { 100_000 };
    let old = deep::<P>(depth, true);
    let marks = deep::<P>(depth, false);
    let key = vec![0u8; depth];
    let mut new = old.clone();
    assert!(new.ptr_eq(&old));
    new.insert(super::walk(&key), 0).unwrap();
    assert!(!new.ptr_eq(&old));
    let at_end = [&new, &old].map(|trie| trie.place(super::walk(&key)));
    assert!(!at_end[0].is_same(at_end[1]));
    let mut called = 0;
    new.for_each_changed(&old, &marks, |_| called += 1);
    assert_eq!(called, depth + 1);
  }
  on_a_small_stack(|| {
    check::<RcKind>();
    check::<ArcKind>();
  });
}

#[test]
fn each_side_kind_looks_up_only_its_own_beginnings() {
  let n: u32 = if cfg!(miri) { 200 } else { 100_000 };
  let mut marks = unsync::Radix::new();
  marks.insert(&[Counted(0)], u32::MAX);
  marks.insert(&[Counted(1)], u32::MAX - 1);
  for i in 0..n {
    marks.insert(&[Counted(0), Counted(i)], i);
  }

  fn build<V: Clone>(kind: usize, tag: u32, mk: impl Fn(u32) -> V) -> unsync::Radix<Counted, V> {
    let mut trie = unsync::Radix::new();
    // Keeps a root node with an unrelated edge so `[Counted(0)]` exercises
    // nothing, a value, the inside of a label, and a node below the root.
    trie.insert(&[Counted(2)], mk(0));
    match kind {
      0 => {} // nothing
      1 => {
        trie.insert(&[Counted(0)], mk(tag));
      } // value
      2 => {
        trie.insert(&[Counted(0), Counted(42), Counted(7)], mk(tag));
      } // inside of a label (first = 42)
      3 => {
        trie.insert(&[Counted(0), Counted(99), Counted(7)], mk(tag));
      } // inside of a label (first = 99)
      4 => {
        trie.insert(&[Counted(0), Counted(42)], mk(tag));
        trie.insert(&[Counted(0), Counted(43)], mk(tag));
      } // node
      _ => unreachable!(),
    }
    trie
  }

  fn run<V: Clone>(marks: &unsync::Radix<Counted, u32>, mk: impl Fn(u32) -> V) {
    let candidates = [42u32, 43, 99];
    for old_kind in 0..5 {
      for new_kind in 0..5 {
        let old = build(old_kind, 1, &mk);
        let new = build(new_kind, 2, &mk);
        let mut expected = vec![];
        if !new.shares_prefix(&old, &[Counted(0)]) {
          expected.push(u32::MAX);
        }
        if !new.shares_prefix(&old, &[Counted(1)]) {
          expected.push(u32::MAX - 1);
        }
        for c in candidates {
          if !new.shares_prefix(&old, &[Counted(0), Counted(c)]) {
            expected.push(c);
          }
        }
        expected.sort();

        COMPARISONS.set(0);
        let mut called = vec![];
        new.for_each_changed(&old, marks, |&mark| called.push(mark));
        let comparisons = COMPARISONS.get();
        called.sort();
        assert_eq!(called, expected, "old={old_kind}, new={new_kind}");
        assert!(
          comparisons < 200,
          "old={old_kind}, new={new_kind}: {comparisons} comparisons"
        );
      }
    }
  }

  run(&marks, |v| v);
  run(&marks, Box::new);

  // Also verify the fallback when a side has more beginnings than there are marks.
  let mut few_marks = unsync::Radix::new();
  few_marks.insert(&[Counted(0), Counted(3)], 3u32);
  few_marks.insert(&[Counted(0), Counted(7)], 7u32);
  let old = unsync::Radix::<Counted, u32>::new();
  let mut new = unsync::Radix::new();
  for i in 0..20 {
    new.insert(&[Counted(0), Counted(i)], i);
  }
  let mut called = vec![];
  new.for_each_changed(&old, &few_marks, |&m| called.push(m));
  called.sort();
  assert_eq!(called, [3, 7]);
}

/// The marks can be a transaction that is still open.
#[test]
fn a_transaction_can_hold_the_marks() {
  let old = sync::Radix::<u8, u32>::new();
  let mut marks = sync::Radix::new().txn();
  marks.insert(b"jobs/", "worker");
  marks.insert(b"users/", "login");
  let mut new = old.txn();
  new.insert(b"jobs/1", 1);
  let mut called = vec![];
  new.for_each_changed(&old, &marks, |name| called.push(*name));
  assert_eq!(called, ["worker"]);
  assert!(new.shares_prefix(&old, b"users/") && !new.ptr_eq(&old));
  let new = new.commit();
  assert!(!new.shares_prefix(&old, b"jobs/"));
}

#[test]
fn for_each_changed_fallback_many_edges_few_marks_and_utf8_and_plain_types() {
  use crate::{BorrowedKey, Utf8};
  use std::string::String;

  // Fallback arm in `for_each_changed`: `old.len() + new.len() >= 16 * marks.len()`
  // when both `old` and `new` are `Target::Node` with `rest == []`.
  fn check_fallback<V: Clone>(make: impl Fn(u8) -> V) {
    let mut old = Trie::new();
    for i in 0u8..20 {
      old.insert(&[i], make(i));
    }
    let mut new = old.clone();
    new.insert(&[5], make(105));
    new.insert(&[20], make(120));
    // `old.len() + new.len() == 41 >= 16 * 1` and `>= 16 * 2`.
    let mut one_hit = Trie::new();
    one_hit.insert(&[5], vec![5]);
    assert_eq!(changed(&new, &old, &one_hit), [[5]]);

    let mut one_miss = Trie::new();
    one_miss.insert(&[7], vec![7]);
    assert!(changed(&new, &old, &one_miss).is_empty());

    let mut one_added = Trie::new();
    one_added.insert(&[20], vec![20]);
    assert_eq!(changed(&new, &old, &one_added), [[20]]);

    let mut two_marks = Trie::new();
    two_marks.insert(&[5], vec![5]);
    two_marks.insert(&[7], vec![7]);
    assert_eq!(changed(&new, &old, &two_marks), [[5]]);

    let mut below_leaf = Trie::new();
    below_leaf.insert(&[5, 99], vec![5, 99]);
    assert!(changed(&new, &old, &below_leaf).is_empty());

    let mut root_mark = Trie::new();
    root_mark.insert(b"".as_slice(), vec![]);
    assert_eq!(changed(&new, &old, &root_mark), [b"".as_slice()]);

    // Subtree edit below `[5]`: fallback descends through `[5]` to child marks.
    let mut sub_new = old.clone();
    sub_new.insert(&[5, 1], make(201));
    let mut sub_marks = Trie::new();
    sub_marks.insert(&[5, 1], vec![5, 1]);
    sub_marks.insert(&[5, 2], vec![5, 2]);
    assert_eq!(changed(&sub_new, &old, &sub_marks), [[5, 1]]);
  }
  check_fallback(u64::from);
  check_fallback(Box::new);

  // `Radix<Utf8, String>` with multi-byte character split ("é" vs "è") and partial-char prefix.
  let mut old_s = unsync::Radix::<Utf8, String>::new();
  old_s.insert("é/1", String::from("a"));
  old_s.insert("è/1", String::from("b"));
  old_s.insert("jobs/1", String::from("c"));
  let mut new_s = old_s.clone();
  new_s.insert("é/2", String::from("d"));
  let half = &Utf8::slice("é")[..1];
  assert!(!new_s.shares_prefix(&old_s, half));
  assert!(!new_s.shares_prefix(&old_s, "é"));
  assert!(new_s.shares_prefix(&old_s, "è"));
  assert!(new_s.shares_prefix(&old_s, "jobs/"));
  let mut marks_s = unsync::Radix::<Utf8, &str>::new();
  marks_s.insert("é", "acute");
  marks_s.insert("è", "grave");
  marks_s.insert("jobs/", "jobs");
  let mut called = vec![];
  new_s.for_each_changed(&old_s, &marks_s, |m| called.push(*m));
  assert_eq!(called, ["acute"]);

  // `Radix<String, Box<u32>>` with `BorrowedKey`.
  let mut old_seg = unsync::Radix::<String, Box<u32>>::new();
  old_seg.insert(BorrowedKey::new(&["ns", "a"]), Box::new(1));
  old_seg.insert(BorrowedKey::new(&["ns", "b"]), Box::new(2));
  let mut new_seg = old_seg.clone();
  new_seg.insert(BorrowedKey::new(&["ns", "a", "x"]), Box::new(3));
  assert!(!new_seg.shares_prefix(&old_seg, BorrowedKey::new(&["ns", "a"])));
  assert!(new_seg.shares_prefix(&old_seg, BorrowedKey::new(&["ns", "b"])));

  // Plain-value bit comparison across `f32`, `bool`, `char`, and signed/unsigned integers.
  let mut f32_old = Trie::<f32>::new();
  f32_old.insert(b"nan", f32::NAN);
  f32_old.insert(b"zero", 0.0f32);
  let mut f32_new = f32_old.clone();
  f32_new.insert(b"nan", f32::NAN);
  f32_new.insert(b"zero", -0.0f32);
  assert!(f32_new.shares_prefix(&f32_old, b"nan"));
  assert!(!f32_new.shares_prefix(&f32_old, b"zero"));

  let mut bool_old = Trie::<bool>::new();
  bool_old.insert(b"a", true);
  let mut bool_new = bool_old.clone();
  bool_new.insert(b"a", true);
  assert!(bool_new.shares_prefix(&bool_old, b"a"));
  bool_new.insert(b"a", false);
  assert!(!bool_new.shares_prefix(&bool_old, b"a"));

  let mut char_old = Trie::<char>::new();
  char_old.insert(b"c", 'é');
  let mut char_new = char_old.clone();
  char_new.insert(b"c", 'é');
  assert!(char_new.shares_prefix(&char_old, b"c"));
  char_new.insert(b"c", 'è');
  assert!(!char_new.shares_prefix(&char_old, b"c"));
}
