use super::*;
use crate::node::NodeArc;
use proptest::prelude::*;
use std::{collections::BTreeMap, vec, vec::Vec};

type Trie = Radix<u8, u32>;

impl<C, V> Radix<C, V>
where
  C: Ord,
{
  /// Test-only: the true value count by walking the trie.
  pub(crate) fn count_values(&self) -> usize {
    self.inner.count_values()
  }

  /// Test-only: whether the trie is in canonical path-compressed form.
  pub(crate) fn is_canonical(&self) -> bool {
    self.inner.is_canonical()
  }

  /// Test-only: the child subtree pointer for the root edge starting with
  /// `first`, for structural-sharing (`ptr_eq`) assertions.
  pub(crate) fn edge_child(
    &self,
    first: &C,
  ) -> Option<NodeArc<crate::node::Node<ArcKind, C, V, Global>, Global>> {
    self.inner.edge_child(first)
  }
}

impl<C, V> Txn<C, V>
where
  C: Ord,
{
  /// Test-only: the true value count by walking the working copy.
  pub(crate) fn count_values(&self) -> usize {
    self.working.count_values()
  }

  /// Test-only: whether the working copy is in canonical path-compressed form.
  pub(crate) fn is_canonical(&self) -> bool {
    self.working.is_canonical()
  }
}

fn bytes(s: &[u8]) -> Vec<u8> {
  s.to_vec()
}

/// Builds a tree by inserting `(key, value)` pairs through one transaction.
fn build<const N: usize>(entries: [(&[u8], u32); N]) -> Trie {
  let mut t = Radix::new().txn();
  for (k, v) in entries {
    t.insert(k, v);
  }
  t.commit()
}

// One-shot edit helpers: each opens a `txn`, applies a single mutator, and commits
// the next immutable tree alongside what the mutator reported — so the persistence
// assertions (the source tree stays frozen) read the same as a single committed edit.
fn one_insert(t: &Trie, key: &[u8], value: u32) -> (Trie, Option<u32>) {
  let mut txn = t.txn();
  let prev = txn.insert(key, value);
  (txn.commit(), prev)
}

fn one_remove(t: &Trie, key: &[u8]) -> (Trie, Option<u32>) {
  let mut txn = t.txn();
  let prev = txn.remove(key);
  (txn.commit(), prev)
}

fn one_remove_descendants(t: &Trie, key: &[u8]) -> (Trie, usize) {
  let mut txn = t.txn();
  let n = txn.remove_descendants(key);
  (txn.commit(), n)
}

fn one_delete_prefix(t: &Trie, key: &[u8]) -> (Trie, usize) {
  let mut txn = t.txn();
  let n = txn.delete_prefix(key);
  (txn.commit(), n)
}

fn one_drain_descendants(t: &Trie, key: &[u8]) -> (Trie, Vec<u32>) {
  let mut txn = t.txn();
  let drained = txn.drain_descendants(key);
  (txn.commit(), drained)
}

fn one_drain_prefix(t: &Trie, key: &[u8]) -> (Trie, Vec<u32>) {
  let mut txn = t.txn();
  let drained = txn.drain_prefix(key);
  (txn.commit(), drained)
}

const fn assert_send<T: Send>() {}
const fn assert_sync<T: Sync>() {}

#[test]
fn sync_radix_is_send_sync() {
  assert_send::<Trie>();
  assert_sync::<Trie>();
  assert_send::<Radix<char, std::string::String>>();
  assert_sync::<Radix<char, std::string::String>>();
  assert_send::<Txn<u8, u32>>();
  assert_sync::<Txn<u8, u32>>();
}

// ----- a committed edit yields a NEW tree, leaving the source frozen (persistence) --

#[test]
fn new_is_empty_and_const() {
  // `new()` is `const` without `watch`; with `watch` it allocates the shared
  // empty-position channel, so it is a runtime value there.
  #[cfg(not(feature = "watch"))]
  let empty: Trie = const { Radix::new() };
  #[cfg(feature = "watch")]
  let empty: Trie = Radix::new();
  assert!(empty.is_empty());

  let (t, prev) = one_insert(&empty, b"abc", 1);
  assert_eq!(prev, None);
  let (t, prev) = one_insert(&t, b"abd", 2);
  assert_eq!(prev, None);
  assert_eq!(t.get(b"abc".as_slice()), Some(&1));
  assert_eq!(t.get(b"abd".as_slice()), Some(&2));
  assert_eq!(t.get(b"ab".as_slice()), None);
  assert_eq!(t.len(), 2);
}

#[test]
fn committed_insert_leaves_source_unchanged() {
  let base = build([(b"a", 1), (b"b", 2)]);
  let (next, prev) = one_insert(&base, b"a", 100);
  assert_eq!(prev, Some(1));
  // The source is frozen; only the committed tree sees the change.
  assert_eq!(base.get(b"a".as_slice()), Some(&1));
  assert_eq!(base.len(), 2);
  assert_eq!(next.get(b"a".as_slice()), Some(&100));
  assert_eq!(next.len(), 2);
}

#[test]
fn committed_remove_persists() {
  let base = build([(b"a", 1), (b"ab", 2), (b"b", 3)]);

  let (after_remove, removed) = one_remove(&base, b"a");
  assert_eq!(removed, Some(1));
  assert_eq!(base.get(b"a".as_slice()), Some(&1)); // source intact
  assert_eq!(after_remove.get(b"a".as_slice()), None);
  assert_eq!(after_remove.len(), 2);

  assert_eq!(base.len(), 3); // source never changed
}

#[test]
fn committed_prefix_ops_persist() {
  let base = build([(b"x", 1), (b"x/y", 2), (b"x/y/z", 3), (b"y", 9)]);

  let (kept, n) = one_remove_descendants(&base, b"x");
  assert_eq!(n, 2);
  assert_eq!(kept.get(b"x".as_slice()), Some(&1)); // strict: self kept
  assert_eq!(kept.len(), 2);
  assert!(kept.is_canonical());

  let (nuked, n) = one_delete_prefix(&base, b"x");
  assert_eq!(n, 3);
  assert_eq!(nuked.get(b"x".as_slice()), None); // node-inclusive: self gone
  assert_eq!(nuked.get(b"y".as_slice()), Some(&9));
  assert_eq!(nuked.len(), 1);
  assert!(nuked.is_canonical());

  // The base is untouched by either prefix op.
  assert_eq!(base.len(), 4);
  assert_eq!(base.get(b"x".as_slice()), Some(&1));
}

#[test]
fn committed_drain_returns_values_and_persists() {
  let base = build([(b"a", 1), (b"a/b", 2), (b"a/b/c", 3)]);

  let (after, mut drained) = one_drain_descendants(&base, b"a");
  drained.sort_unstable();
  assert_eq!(drained, vec![2, 3]);
  assert_eq!(after.get(b"a".as_slice()), Some(&1));
  assert_eq!(after.get(b"a/b".as_slice()), None);
  // base keeps everything (drain clones values out; source tree unchanged).
  assert_eq!(base.len(), 3);
  assert_eq!(base.get(b"a/b/c".as_slice()), Some(&3));

  let (after_prefix, drained) = one_drain_prefix(&base, b"a");
  assert_eq!(drained, vec![1, 2, 3]); // node-inclusive, ascending
  assert!(after_prefix.is_empty());
  assert_eq!(base.len(), 3);
}

#[test]
fn ancestors_inclusive_and_strict() {
  let t = build([(b"a", 1), (b"abc", 3)]);
  assert_eq!(t.get_ancestor(b"abc".as_slice()), Some(&3)); // inclusive
  assert_eq!(t.get_ancestor(b"abcd".as_slice()), Some(&3));
  assert_eq!(t.strict_ancestor(b"abc".as_slice()), Some(&1)); // exclusive
  assert!(t.has_ancestor(b"abc".as_slice()));
  assert!(!t.has_ancestor(b"x".as_slice()));
}

#[test]
fn iterators_over_arc_face() {
  let t = build([(b"a", 1), (b"ab", 2), (b"abc", 3), (b"b", 4)]);

  let mut all: Vec<u32> = t.values().copied().collect();
  all.sort_unstable();
  assert_eq!(all, vec![1, 2, 3, 4]);

  let mut anc: Vec<u32> = t.ancestors(b"abc".as_slice()).copied().collect();
  anc.sort_unstable();
  assert_eq!(anc, vec![1, 2, 3]);

  let mut desc: Vec<u32> = t.descendants(b"a".as_slice()).copied().collect();
  desc.sort_unstable();
  assert_eq!(desc, vec![2, 3]);
}

// ----- Txn: batching, read-your-writes, commit isolation ------------------

#[test]
fn txn_batches_then_commits() {
  let base: Trie = Radix::new();
  let mut txn = base.txn();
  assert_eq!(txn.insert(&bytes(b"a"), 1), None);
  assert_eq!(txn.insert(&bytes(b"ab"), 2), None);
  assert_eq!(txn.insert(&bytes(b"a"), 10), Some(1)); // replace within the txn
  assert_eq!(txn.len(), 2);
  let committed = txn.commit();

  assert_eq!(committed.len(), 2);
  assert_eq!(committed.get(b"a".as_slice()), Some(&10));
  assert_eq!(base.len(), 0); // the source tree never changed
}

#[test]
fn txn_read_your_writes() {
  let base = build([(b"a", 1)]);
  let mut txn = base.txn();
  // Reads observe edits made within the same txn.
  assert_eq!(txn.get(b"a".as_slice()), Some(&1));
  txn.insert(&bytes(b"ab"), 2);
  txn.insert(&bytes(b"b"), 3);
  assert_eq!(txn.get(b"ab".as_slice()), Some(&2));
  assert!(txn.contains(b"b".as_slice()));
  assert_eq!(txn.get_ancestor(b"abc".as_slice()), Some(&2));
  assert_eq!(txn.strict_ancestor(b"ab".as_slice()), Some(&1));
  assert!(txn.has_ancestor(b"abc".as_slice()));

  let mut anc: Vec<u32> = txn.ancestors(b"ab".as_slice()).copied().collect();
  anc.sort_unstable();
  assert_eq!(anc, vec![1, 2]);
  let mut all: Vec<u32> = txn.values().copied().collect();
  all.sort_unstable();
  assert_eq!(all, vec![1, 2, 3]);
  let mut desc: Vec<u32> = txn.descendants(b"a".as_slice()).copied().collect();
  desc.sort_unstable();
  assert_eq!(desc, vec![2]);

  // The base is unaffected until (and even after) commit.
  assert_eq!(base.len(), 1);
}

#[test]
fn txn_dropped_without_commit_discards_edits() {
  let base = build([(b"a", 1)]);
  {
    let mut txn = base.txn();
    txn.insert(&bytes(b"b"), 2);
    txn.clear();
    txn.insert(&bytes(b"c"), 3);
    // txn dropped here without commit.
  }
  assert_eq!(base.len(), 1);
  assert_eq!(base.get(b"a".as_slice()), Some(&1));
  assert_eq!(base.get(b"c".as_slice()), None);
}

#[test]
fn txn_clear_then_commit() {
  let base = build([(b"a", 1), (b"b", 2)]);
  let mut txn = base.txn();
  txn.clear();
  assert!(txn.is_empty());
  txn.insert(&bytes(b"z"), 9);
  let committed = txn.commit();
  assert_eq!(committed.len(), 1);
  assert_eq!(committed.get(b"z".as_slice()), Some(&9));
  assert_eq!(base.len(), 2); // source untouched
}

// ----- FromIterator --------------------------------------------------------

#[test]
fn from_iterator_builds_tree() {
  let t: Trie = [
    (bytes(b"a"), 1u32),
    (bytes(b"ab"), 2),
    (bytes(b"a"), 10), // later key wins
    (bytes(b"b"), 3),
  ]
  .into_iter()
  .collect();
  assert_eq!(t.len(), 3);
  assert_eq!(t.get(b"a".as_slice()), Some(&10));
  assert_eq!(t.get(b"ab".as_slice()), Some(&2));
  assert_eq!(t.get(b"b".as_slice()), Some(&3));
  assert!(t.is_canonical());
}

// ----- snapshot isolation & structural sharing (Arc) ----------------------

#[test]
fn clone_is_snapshot_isolated() {
  let snap = build([(b"k", 1)]);
  let (live, _) = one_insert(&snap, b"k", 2);
  let (live, _) = one_insert(&live, b"k2", 3);
  assert_eq!(snap.get(b"k".as_slice()), Some(&1));
  assert_eq!(snap.get(b"k2".as_slice()), None);
  assert_eq!(live.get(b"k".as_slice()), Some(&2));
}

#[test]
fn unchanged_subtree_is_shared() {
  let snap = build([(b"a/x", 1), (b"b/y", 2)]);
  let (live, _) = one_insert(&snap, b"a/z", 3); // touches only "a"

  let snap_b = snap.edge_child(&b'b').expect("b edge");
  let t_b = live.edge_child(&b'b').expect("b edge");
  assert!(
    NodeArc::ptr_eq(&snap_b, &t_b),
    "the untouched b subtree must be shared"
  );
  let snap_a = snap.edge_child(&b'a').expect("a edge");
  let t_a = live.edge_child(&b'a').expect("a edge");
  assert!(!NodeArc::ptr_eq(&snap_a, &t_a));
}

#[test]
fn txn_unchanged_subtree_is_shared_after_commit() {
  let snap = build([(b"a/x", 1), (b"b/y", 2)]);
  let mut txn = snap.txn();
  txn.insert(&bytes(b"a/z"), 3); // touches only "a"
  let live = txn.commit();

  let snap_b = snap.edge_child(&b'b').expect("b edge");
  let t_b = live.edge_child(&b'b').expect("b edge");
  assert!(
    NodeArc::ptr_eq(&snap_b, &t_b),
    "an untouched subtree must stay shared across a txn commit"
  );
}

#[test]
fn drain_shared_subtree_clones_not_moves() {
  let snap = build([(b"a", 1), (b"a/b", 2), (b"a/b/c", 3)]);

  let (live, mut drained) = one_drain_descendants(&snap, b"a");
  drained.sort_unstable();
  assert_eq!(drained, vec![2, 3]);
  assert_eq!(live.get(b"a".as_slice()), Some(&1));
  assert_eq!(live.get(b"a/b".as_slice()), None);

  // The original still has everything (values were cloned, not stolen).
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"a/b".as_slice()), Some(&2));
  assert_eq!(snap.get(b"a/b/c".as_slice()), Some(&3));
  assert_eq!(snap.len(), 3);
}

#[test]
fn remove_descendants_keeps_self() {
  let base = build([(b"a", 1), (b"ab", 2), (b"ac", 3), (b"b", 4)]);
  let (t, n) = one_remove_descendants(&base, b"a");
  assert_eq!(n, 2);
  assert_eq!(t.get(b"a".as_slice()), Some(&1));
  assert_eq!(t.get(b"b".as_slice()), Some(&4));
  assert_eq!(t.len(), 2);
  assert!(t.is_canonical());
}

#[test]
fn cross_thread_snapshot() {
  // A `sync::Radix` snapshot can be moved into another thread and read there.
  use std::thread;
  let snap = build([(b"a/b/c", 7)]);
  let h = thread::spawn(move || snap.get(b"a/b/c".as_slice()).copied());
  assert_eq!(h.join().unwrap(), Some(7));
}

// ----- lock-free shared holder via ArcSwap --------------------------------

// A long many-thread CAS stress test: skipped under miri (the arc-swap debt-list
// machinery across 11 threads × thousands of iterations is prohibitively slow
// there). The CAS protocol's correctness is also covered by `examples/sync.rs`.
#[test]
#[cfg_attr(miri, ignore)]
fn lock_free_arcswap_writers_all_land() {
  use arc_swap::ArcSwap;
  use std::{sync::Arc, thread};

  let holder: Arc<ArcSwap<Radix<u8, u32>>> = Arc::new(ArcSwap::from_pointee(Radix::new()));

  const WRITERS: u8 = 8;

  thread::scope(|s| {
    // Reader threads load wait-free snapshots while writers publish concurrently.
    for _ in 0..3 {
      let holder = Arc::clone(&holder);
      s.spawn(move || {
        for _ in 0..2000 {
          let snap = holder.load();
          // Every loaded snapshot is internally consistent regardless of races.
          assert_eq!(snap.len(), snap.count_values());
          assert!(snap.is_canonical());
        }
      });
    }

    // Each writer inserts its own distinct key with a CAS retry loop, so no write
    // is ever silently lost even when two writers race on the same prior version.
    for w in 0..WRITERS {
      let holder = Arc::clone(&holder);
      s.spawn(move || {
        loop {
          let current = holder.load_full();
          let mut txn = current.txn();
          txn.insert([w].as_slice(), u32::from(w));
          let next = Arc::new(txn.commit());
          let prev = holder.compare_and_swap(&current, next);
          if Arc::ptr_eq(&current, &prev) {
            break; // our publish won
          }
          // Lost the race: loop and retry against the latest published tree.
        }
      });
    }
  });

  // After every writer joins, all keys are present exactly once.
  let final_tree = holder.load_full();
  assert_eq!(final_tree.len(), usize::from(WRITERS));
  for w in 0..WRITERS {
    assert_eq!(final_tree.get([w].as_slice()), Some(&u32::from(w)));
  }
  assert!(final_tree.is_canonical());
}

// ----- proptest: the Arc path matches the reference model ------------------

prop_compose! {
  fn key_strategy()(v in prop::collection::vec(0u8..6, 0..6)) -> Vec<u8> { v }
}

#[derive(Clone, Debug)]
enum Op {
  Insert(Vec<u8>, u32),
  Remove(Vec<u8>),
  DeleteExact(Vec<u8>),
  RemoveDescendants(Vec<u8>),
}

fn op_strategy() -> impl Strategy<Value = Op> {
  prop_oneof![
    (key_strategy(), 0u32..1000).prop_map(|(k, v)| Op::Insert(k, v)),
    key_strategy().prop_map(Op::Remove),
    key_strategy().prop_map(Op::DeleteExact),
    key_strategy().prop_map(Op::RemoveDescendants),
  ]
}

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
  // The sequence of ops is applied through one transaction (read-your-writes),
  // matching the in-place reference model; this also exercises `Txn` end to end.
  #[test]
  fn model_matches_reference(ops in prop::collection::vec(op_strategy(), 0..if cfg!(miri) { 16 } else { 60 })) {
    let mut txn: Txn<u8, u32> = Radix::new().txn();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    for op in ops {
      match op {
        Op::Insert(k, v) => {
          prop_assert_eq!(txn.insert(&k.clone(), v), model.insert(k, v));
        }
        Op::Remove(k) => {
          prop_assert_eq!(txn.remove(k.as_slice()), model.remove(&k));
        }
        Op::DeleteExact(k) => {
          prop_assert_eq!(txn.delete_exact(k.as_slice()), model.remove(&k).is_some());
        }
        Op::RemoveDescendants(k) => {
          prop_assert_eq!(
            txn.remove_descendants(k.as_slice()),
            model_remove_descendants(&mut model, &k)
          );
        }
      }
      prop_assert_eq!(txn.len(), model.len());
      prop_assert_eq!(txn.len(), txn.count_values());
      prop_assert!(txn.is_canonical());
      for (k, v) in &model {
        prop_assert_eq!(txn.get(k.as_slice()), Some(v));
      }
    }

    // Committing yields an immutable tree with the same contents.
    let trie = txn.commit();
    prop_assert_eq!(trie.len(), model.len());
    prop_assert_eq!(trie.len(), trie.count_values());
    prop_assert!(trie.is_canonical());
    for (k, v) in &model {
      prop_assert_eq!(trie.get(k.as_slice()), Some(v));
    }
  }
}

#[test]
fn committed_insert_preserves_each_prior_version() {
  // A chain of committed inserts: every intermediate tree stays frozen at its own
  // contents — persistence across the whole history, not just the last snapshot.
  let v0: Trie = Radix::new();
  let (v1, _) = one_insert(&v0, b"a", 1);
  let (v2, _) = one_insert(&v1, b"b", 2);
  let (v3, _) = one_insert(&v2, b"c", 3);

  assert_eq!(v0.len(), 0);
  assert_eq!(v1.len(), 1);
  assert_eq!(v2.len(), 2);
  assert_eq!(v3.len(), 3);
  assert_eq!(v1.get(b"b".as_slice()), None);
  assert_eq!(v2.get(b"c".as_slice()), None);
  assert_eq!(v3.get(b"a".as_slice()), Some(&1));
}

// ----- go-immutable-radix parity (Arc face) -------------------------------

use core::ops::Bound;

#[test]
fn min_max_empty_and_populated() {
  let empty: Trie = Radix::new();
  assert_eq!(empty.minimum(), None);
  assert_eq!(empty.maximum(), None);

  let t = build([(b"a", 1), (b"abc", 2), (b"abd", 3), (b"b", 4)]);
  assert_eq!(t.minimum(), Some((bytes(b"a"), &1)));
  assert_eq!(t.maximum(), Some((bytes(b"b"), &4)));
}

#[test]
fn delete_prefix_is_node_inclusive_and_vs_remove_descendants() {
  let base = build([(b"x", 1), (b"x/y", 2), (b"x/y/z", 3), (b"y", 9)]);

  let (keep, n) = one_remove_descendants(&base, b"x");
  assert_eq!(n, 2);
  assert_eq!(keep.get(b"x".as_slice()), Some(&1)); // kept
  assert_eq!(keep.len(), 2);
  assert!(keep.is_canonical());

  let (nuke, n) = one_delete_prefix(&base, b"x");
  assert_eq!(n, 3);
  assert_eq!(nuke.get(b"x".as_slice()), None); // removed
  assert_eq!(nuke.get(b"y".as_slice()), Some(&9));
  assert_eq!(nuke.len(), 1);
  assert!(nuke.is_canonical());
}

#[test]
fn drain_prefix_ascending_and_shared_clones() {
  let snap = build([(b"a", 1), (b"a/b", 2), (b"a/c", 3)]);
  // value at key first, then strict descendants ascending
  let (live, drained) = one_drain_prefix(&snap, b"a");
  assert_eq!(drained, vec![1, 2, 3]);
  assert!(live.is_empty());
  // original intact (values cloned, not stolen)
  assert_eq!(snap.get(b"a".as_slice()), Some(&1));
  assert_eq!(snap.get(b"a/b".as_slice()), Some(&2));
  assert_eq!(snap.get(b"a/c".as_slice()), Some(&3));
  assert_eq!(snap.len(), 3);
}

#[test]
fn reverse_iteration() {
  let t = build([(b"a", 1), (b"ab", 2), (b"abc", 3), (b"b", 4)]);
  let rev: Vec<u32> = t.values_rev().copied().collect();
  assert_eq!(rev, vec![4, 3, 2, 1]);
  let drev: Vec<u32> = t.descendants_rev(b"a".as_slice()).copied().collect();
  assert_eq!(drev, vec![3, 2]); // strict descendants ab, abc descending
}

fn rng(t: &Trie, lo: Bound<&[u8]>, hi: Bound<&[u8]>) -> Vec<(Vec<u8>, u32)> {
  t.range::<[u8], _>((lo, hi)).map(|(k, v)| (k, *v)).collect()
}

#[test]
fn range_bound_combinations_and_seek() {
  use core::ops::Bound::{Excluded, Included, Unbounded};
  let t = build([(b"a", 1), (b"b", 2), (b"c", 3), (b"d", 4)]);

  assert_eq!(rng(&t, Unbounded, Unbounded).len(), 4);
  assert_eq!(
    rng(&t, Included(b"b"), Excluded(b"d")),
    vec![(bytes(b"b"), 2), (bytes(b"c"), 3)]
  );
  assert_eq!(
    rng(&t, Excluded(b"b"), Included(b"c")),
    vec![(bytes(b"c"), 3)]
  );
  assert_eq!(rng(&t, Excluded(b"b"), Excluded(b"c")), vec![]);
  assert_eq!(
    rng(&t, Included(b"c"), Included(b"c")),
    vec![(bytes(b"c"), 3)]
  );
  // inverted bounds → empty, no panic
  assert_eq!(rng(&t, Included(b"d"), Included(b"a")), vec![]);

  let seek = |k: &[u8]| -> Vec<u32> { t.seek_lower_bound(k).map(|(_, v)| *v).collect() };
  assert_eq!(seek(b""), vec![1, 2, 3, 4]); // before all
  assert_eq!(seek(b"b"), vec![2, 3, 4]); // exact
  assert_eq!(seek(b"bb"), vec![3, 4]); // between
  assert_eq!(seek(b"z"), vec![]); // after all
}

#[test]
fn reverse_range_and_seek_on_arc_face() {
  let t = build([(b"a", 1), (b"b", 2), (b"c", 3), (b"d", 4)]);
  // range_rev yields (key, value) descending.
  let full: Vec<(Vec<u8>, u32)> = t
    .range_rev::<[u8], _>((Bound::Unbounded, Bound::Unbounded))
    .map(|(k, v)| (k, *v))
    .collect();
  assert_eq!(
    full,
    vec![
      (bytes(b"d"), 4),
      (bytes(b"c"), 3),
      (bytes(b"b"), 2),
      (bytes(b"a"), 1)
    ]
  );
  // seek_reverse_lower_bound: keys <= k, descending.
  let rseek = |k: &[u8]| -> Vec<u32> { t.seek_reverse_lower_bound(k).map(|(_, v)| *v).collect() };
  assert_eq!(rseek(b"c"), vec![3, 2, 1]); // exact
  assert_eq!(rseek(b"bb"), vec![2, 1]); // between
  assert_eq!(rseek(b""), vec![]); // before all
}

#[test]
fn descendants_inclusive_on_radix_and_txn() {
  let base = build([(b"a", 1), (b"ab", 2), (b"abc", 3)]);
  // Radix: node-inclusive includes the value at the prefix, strict excludes it.
  assert_eq!(
    base
      .descendants_inclusive(b"a".as_slice())
      .copied()
      .collect::<Vec<_>>(),
    vec![1, 2, 3]
  );
  assert_eq!(
    base
      .descendants(b"a".as_slice())
      .copied()
      .collect::<Vec<_>>(),
    vec![2, 3]
  );
  // Txn: read-your-writes through the working copy.
  let mut txn = base.txn();
  txn.insert(b"ad".as_slice(), 4);
  assert_eq!(
    txn
      .descendants_inclusive(b"a".as_slice())
      .copied()
      .collect::<Vec<_>>(),
    vec![1, 2, 3, 4]
  );
}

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
    // Build immutably from the entries, then exercise ordered reads and a
    // committed `drain_prefix` against the reference model.
    let entries_keyed: Vec<(Vec<u8>, u32)> = entries.clone();
    let trie: Trie = entries_keyed.into_iter().collect();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    for (k, v) in entries {
      model.insert(k, v);
    }

    prop_assert_eq!(
      trie.minimum().map(|(k, v)| (k, *v)),
      model.iter().next().map(|(k, v)| (k.clone(), *v))
    );
    prop_assert_eq!(
      trie.maximum().map(|(k, v)| (k, *v)),
      model.iter().next_back().map(|(k, v)| (k.clone(), *v))
    );

    let model_vals: Vec<u32> = model.values().copied().collect();
    let rev: Vec<u32> = trie.values_rev().copied().collect();
    let mut want_rev = model_vals.clone();
    want_rev.reverse();
    prop_assert_eq!(rev, want_rev);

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

    let seek: Vec<(Vec<u8>, u32)> =
      trie.seek_lower_bound(del.as_slice()).map(|(k, v)| (k, *v)).collect();
    prop_assert_eq!(seek, model_range(&model, Bound::Included(del.as_slice()), Bound::Unbounded));

    // range_rev == reverse of forward range, over every bound-kind combination.
    for &lo in &los {
      for &hi in &his {
        let got_rev: Vec<(Vec<u8>, u32)> = trie
          .range_rev::<[u8], _>((lo, hi))
          .map(|(k, v)| (k, *v))
          .collect();
        let mut want_rev = model_range(&model, lo, hi);
        want_rev.reverse();
        prop_assert_eq!(got_rev, want_rev);
      }
    }

    // seek_reverse_lower_bound(k) == reverse of range(..=k): keys <= k, descending.
    let rseek: Vec<(Vec<u8>, u32)> = trie
      .seek_reverse_lower_bound(del.as_slice())
      .map(|(k, v)| (k, *v))
      .collect();
    let mut rseek_want = model_range(&model, Bound::Unbounded, Bound::Included(del.as_slice()));
    rseek_want.reverse();
    prop_assert_eq!(rseek, rseek_want);

    // node-inclusive descendants == strict descendants plus the value at the key.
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

    // walk_prefix (inclusive) == model keys with del as a prefix, (key, value) asc.
    let wp: Vec<(Vec<u8>, u32)> = trie.walk_prefix(del.as_slice()).map(|(k, v)| (k, *v)).collect();
    let wp_want: Vec<(Vec<u8>, u32)> = model
      .iter()
      .filter(|(k, _)| k.starts_with(&del))
      .map(|(k, v)| (k.clone(), *v))
      .collect();
    prop_assert_eq!(&wp, &wp_want);
    let wpr: Vec<(Vec<u8>, u32)> = trie
      .walk_prefix_rev(del.as_slice())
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
      .walk_prefix_strict_rev(del.as_slice())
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

    // delete_prefix removes the at-or-below set; drain_prefix returns it ascending.
    let (drained_trie, drained) = one_drain_prefix(&trie, del.as_slice());
    let want_drained: Vec<u32> = model
      .iter()
      .filter(|(k, _)| k.starts_with(&del))
      .map(|(_, v)| *v)
      .collect();
    prop_assert_eq!(&drained, &want_drained);
    let removed = model_delete_prefix(&mut model, &del);
    prop_assert_eq!(drained.len(), removed);
    prop_assert_eq!(drained_trie.len(), model.len());
    prop_assert_eq!(drained_trie.len(), drained_trie.count_values());
    prop_assert!(drained_trie.is_canonical());
    for (k, v) in &model {
      prop_assert_eq!(drained_trie.get(k.as_slice()), Some(v));
    }
    // The pre-drain tree is frozen at its own contents (persistence).
    prop_assert!(trie.is_canonical());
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
fn split_panic_in_label_clone_keeps_txn_consistent() {
  // Edge "[1,2,3]". Inserting "[1,2,4]" splits it at "[1,2]", cloning the head/tail
  // labels. A panic during that clone must not have detached the original edge.
  let mut t: Txn<KeyBomb, u32> = Radix::<KeyBomb, u32>::new().txn();
  t.insert(&key(&[1, 2, 3]), 100);
  assert_eq!(t.len(), 1);

  // Insert is iterator-native: it clones only STORED components. The split first
  // collects the divergent suffix (`[4]`, one clone), then the head/tail label
  // clones. Arm to fire on the second clone — partway through the split's label
  // copying, before the infallible splice.
  KEY_FUSE.with(|c| c.set(Some(1)));
  let r = catch_unwind(AssertUnwindSafe(|| t.insert(&key(&[1, 2, 4]), 200)));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err(), "the armed split clone must have panicked");

  // The pre-existing key still resolves and `len` is unchanged.
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&100));
  assert_eq!(t.get(key(&[1, 2, 4]).as_slice()), None);
  assert_eq!(t.len(), 1);
  assert_eq!(t.count_values(), 1);
}

#[test]
fn drain_descendants_panic_in_value_clone_keeps_txn_intact() {
  // Draining clones every descendant value out FIRST; a panic there must leave the
  // working copy and `len` completely untouched (nothing unlinked yet).
  let mut t: Txn<KeyBomb, ValBomb> = Radix::<KeyBomb, ValBomb>::new().txn();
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
fn remove_descendants_never_clones_values_through_txn() {
  // `remove_descendants` is count-only: it must not clone any `V`. Arm the VALUE
  // fuse to fire on the very first value clone — if the count-only path ever clones
  // a value, this fails.
  let mut t: Txn<KeyBomb, ValBomb> = Radix::<KeyBomb, ValBomb>::new().txn();
  t.insert(&key(&[1]), ValBomb(1));
  t.insert(&key(&[1, 2]), ValBomb(2));
  t.insert(&key(&[1, 2, 3]), ValBomb(3));
  assert_eq!(t.len(), 3);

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
fn delete_prefix_on_shared_working_copy_never_clones_removed_values() {
  // `delete_prefix` is count-only and node-inclusive. Even when the txn shares the
  // subtree with the source tree — so mutation copies the path to the prefix — it
  // must not clone the VALUES being removed (it unlinks the doomed edge). The prefix
  // is a direct child of the (valueless) root, so no ancestor value is on the copied
  // path: the expected value-clone count is exactly zero.
  let source: Radix<KeyBomb, ValBomb> = {
    let mut t = Radix::<KeyBomb, ValBomb>::new().txn();
    t.insert(&key(&[1]), ValBomb(1));
    t.insert(&key(&[1, 2]), ValBomb(2));
    t.insert(&key(&[1, 3]), ValBomb(3));
    t.commit()
  };
  let mut t = source.txn(); // shares the whole subtree with `source`
  assert_eq!(t.len(), 3);

  VAL_FUSE.with(|c| c.set(Some(0))); // panic on ANY value clone
  let removed = catch_unwind(AssertUnwindSafe(|| t.delete_prefix(key(&[1]).as_slice())));
  VAL_FUSE.with(|c| c.set(None));

  assert_eq!(
    removed.ok(),
    Some(3),
    "delete_prefix must not clone any removed value, even on a shared working copy"
  );
  assert_eq!(t.len(), 0);
  assert_eq!(t.count_values(), 0);
  // The source tree is untouched (structural sharing preserved).
  assert_eq!(source.len(), 3);
  assert_eq!(source.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
}

#[test]
fn delete_prefix_may_clone_a_retained_ancestor_value() {
  // The copy-on-write boundary: delete_prefix clones no REMOVED value, but on a
  // working copy shared with the source it still duplicates the RETAINED ancestors
  // on the path to the prefix — including their values, exactly like every mutator.
  let source: Radix<KeyBomb, ValBomb> = {
    let mut t = Radix::<KeyBomb, ValBomb>::new().txn();
    t.insert(&key(&[1]), ValBomb(1)); // retained ancestor — has a value
    t.insert(&key(&[1, 2]), ValBomb(2)); // the deleted prefix
    t.commit()
  };
  let mut t = source.txn(); // shares the path with `source`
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
  // Strong exception: the panic before any unlink leaves the working copy intact.
  assert_eq!(t.len(), 2);
  assert_eq!(t.count_values(), 2);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
  assert_eq!(source.len(), 2);
}

// ----- watch -------------------------------------------------------------------

#[cfg(all(feature = "watch", feature = "std"))]
mod watch {
  use super::*;
  use std::time::Duration;

  // The listener is armed before the writer commits+notifies, so a fired
  // notification is already delivered by the time we wait — this bound only guards
  // against a hang.
  const FIRED: Duration = Duration::from_secs(2);
  // A short bound for "must stay quiet" assertions.
  const QUIET: Duration = Duration::from_millis(50);

  #[test]
  fn watch_key_fires_on_change() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0); // commit builds; publish-then-notify fires
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn watch_key_async_fires() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    pollster::block_on(w.changed());
  }

  #[test]
  fn noop_commit_does_not_fire() {
    // An empty no-op commit followed by a notify must stay quiet: nothing changed,
    // so the diff fires nothing.
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    let r1 = r0.txn().commit();
    r1.notify_changes_since(&r0);
    assert!(!w.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_prefix_fires_on_descendant() {
    let r0 = build([(b"a", 1), (b"b", 2)]);
    let w = r0.watch_prefix(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"ax".as_slice(), 9);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn watch_prefix_quiet_on_unrelated_subtree() {
    let r0 = build([(b"a", 1), (b"b", 2)]);
    let w = r0.watch_prefix(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"bz".as_slice(), 9);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(!w.block_wait_timeout(QUIET));
  }

  #[test]
  fn split_above_watched_key_stays_quiet() {
    // Inserting "abd" splits the edge ABOVE "abc" but leaves the node at "abc"
    // physically shared, so a watch on "abc" must NOT fire (the diff prunes it).
    let r0 = build([(b"abc", 1)]);
    let w = r0.watch(b"abc".as_slice());
    let mut t = r0.txn();
    t.insert(b"abd".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(!w.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_after_commit_is_already_ready() {
    // Sticky-flag guard: after a change is committed AND published (notified),
    // arming a watch on the now-superseded base must resolve immediately (the node
    // was already fired), not hang.
    let r0 = build([(b"a", 1)]);
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0); // fires + stickies r0's "a" node
    let w = r0.watch(b"a".as_slice()); // armed AFTER the publish
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn merge_above_watched_key_stays_quiet() {
    // Removing "a" merges the "a" and "bc" edges into "abc" while REUSING the node
    // at "abc"; a watch on "abc" must NOT fire (only the merged-away "a" changed).
    let r0 = build([(b"a", 1), (b"abc", 3)]);
    let w = r0.watch(b"abc".as_slice());
    let mut t = r0.txn();
    assert_eq!(t.remove(b"a".as_slice()), Some(1));
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(!w.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_key_fires_on_removal() {
    // Removing the watched key replaces its node (Some -> None), so the watch fires.
    let r0 = build([(b"a", 1), (b"b", 2)]);
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    assert_eq!(t.remove(b"a".as_slice()), Some(1));
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn delete_prefix_fires_subtree_and_sibling_stays_quiet() {
    // go's TestTrackMutate_DeletePrefix: a partial `delete_prefix` fires the watches
    // under the prefix (and the prefix watch), while an untouched sibling stays quiet.
    let r0 = build([(b"p/a", 1), (b"p/b", 2), (b"q", 9)]);
    let wa = r0.watch(b"p/a".as_slice());
    let wb = r0.watch(b"p/b".as_slice());
    let wp = r0.watch_prefix(b"p".as_slice());
    let wq = r0.watch(b"q".as_slice());
    let mut t = r0.txn();
    assert_eq!(t.delete_prefix(b"p".as_slice()), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(wa.block_wait_timeout(FIRED));
    assert!(wb.block_wait_timeout(FIRED));
    assert!(wp.block_wait_timeout(FIRED));
    // "q" is a shared, ptr-equal sibling subtree — the diff prunes it, so it is quiet.
    assert!(!wq.block_wait_timeout(QUIET));
  }

  #[test]
  fn merge_reuse_then_modify_fires() {
    // go's TestTrackMutate_cachedNodeChange: a node reused by a merge stays quiet for
    // that transition, but a LATER change to it fires a freshly armed watch.
    let r0 = build([(b"a", 1), (b"abc", 3)]);
    let mut t = r0.txn();
    assert_eq!(t.remove(b"a".as_slice()), Some(1)); // merges, reusing the "abc" node
    let r1 = t.commit();
    r1.notify_changes_since(&r0);

    // Re-arm on the merged version, then change the reused node's value.
    let w = r1.watch(b"abc".as_slice());
    let mut t = r1.txn();
    assert_eq!(t.insert(b"abc".as_slice(), 30), Some(3));
    let r2 = t.commit();
    r2.notify_changes_since(&r1);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn watch_absent_key_fires_on_creation() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"z".as_slice());
    let mut t = r0.txn();
    t.insert(b"z".as_slice(), 9);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn watch_empty_tree_fires_on_first_insert() {
    let r0: Trie = Radix::new();
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 1);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn lost_cas_does_not_poison() {
    // Under lock-free CAS publishing, two txns open from the same base. One wins and
    // notifies; the other is committed but DISCARDED (a lost CAS) and never notifies.
    // The losing commit must not poison the keys it touched: a watch on the loser's
    // key, armed on the base, must stay quiet because that tree was never published.
    let base = build([(b"a", 10), (b"b", 20)]);
    let w_b = base.watch(b"b".as_slice()); // armed before any commit

    // The winner: changes "a", publishes (notifies).
    let mut t1 = base.txn();
    t1.insert(b"a".as_slice(), 11);
    let r1 = t1.commit();
    r1.notify_changes_since(&base);

    // The loser: changes "b", commits, but its CAS lost — so it is dropped and
    // notify is NEVER called.
    let mut t2 = base.txn();
    t2.insert(b"b".as_slice(), 21);
    let _r2 = t2.commit(); // dropped without notify

    // "b" was only touched by the discarded tree, so its watch must stay quiet.
    assert!(
      !w_b.block_wait_timeout(QUIET),
      "a lost CAS must not poison the keys it touched"
    );
  }

  #[test]
  fn empty_noop_then_insert_fires() {
    // Per-epoch empty slot: an empty -> empty no-op commit carries the same empty
    // slot, so a watch armed on the ORIGINAL empty version still fires when a later
    // insert is published against the no-op commit.
    let r0: Trie = Radix::new();
    let k = b"k".as_slice();
    let w = r0.watch(k);

    let r1 = r0.txn().commit(); // empty -> empty no-op: r1.empty == r0.empty
    r1.notify_changes_since(&r0); // still empty -> still empty: fires nothing

    let mut t = r1.txn();
    t.insert(k, 1);
    let r2 = t.commit();
    r2.notify_changes_since(&r1); // empty -> non-empty: fires r1.empty (== r0.empty)

    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  fn get_watch_reads_and_arms() {
    // `get_watch` returns the current value and a Watch armed on the same snapshot;
    // the Watch fires on the next published change.
    let r0 = build([(b"a", 1)]);
    let (value, w) = r0.get_watch(b"a".as_slice());
    assert_eq!(value, Some(&1));

    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(w.block_wait_timeout(FIRED));
  }

  #[test]
  #[cfg_attr(miri, ignore = "blocks a real thread on a wall-clock timeout")]
  fn watch_wakes_a_blocked_thread() {
    use std::sync::mpsc;
    let r0 = build([(b"k", 1)]);
    let w = r0.watch(b"k".as_slice());
    let (tx, rx) = mpsc::channel();
    let h = std::thread::spawn(move || {
      w.block_wait();
      tx.send(()).unwrap();
    });
    let mut t = r0.txn();
    t.insert(b"k".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    rx.recv_timeout(FIRED)
      .expect("watcher thread should have woken");
    h.join().unwrap();
  }

  #[test]
  fn notify_fires_all_changed() {
    // One publish-time notify must wake EVERY changed key. The diff collects all
    // changed slots and then fires them, so a single `notify_changes_since` covering
    // three changed keys wakes all three watches.
    let base = build([(b"a", 1), (b"b", 2), (b"c", 3)]);
    let wa = base.watch(b"a".as_slice());
    let wb = base.watch(b"b".as_slice());
    let wc = base.watch(b"c".as_slice());

    let mut t = base.txn();
    t.insert(b"a".as_slice(), 11);
    t.insert(b"b".as_slice(), 22);
    t.insert(b"c".as_slice(), 33);
    let r1 = t.commit();
    r1.notify_changes_since(&base);

    assert!(wa.block_wait_timeout(FIRED));
    assert!(wb.block_wait_timeout(FIRED));
    assert!(wc.block_wait_timeout(FIRED));
  }

  #[test]
  fn net_empty_noop_stays_quiet() {
    // A net-empty txn (insert-then-remove the same key from an empty base) commits
    // `len == 0`; canonicalizing logical-empty to physical-None keeps it a None ->
    // None transition, so it publishes nothing and wakes no empty watcher. A LATER
    // real insert must still wake a watch armed on the ORIGINAL empty version
    // (per-epoch carry). `wait_timeout` consumes a `Watch`, so arm two on `r0`.
    let r0: Trie = Radix::new();
    let k = b"k".as_slice();
    let w_quiet = r0.watch(k); // checks the net-empty no-op stays quiet
    let w_fire = r0.watch(k); // checks the later real insert still fires

    // Net-empty no-op: insert then remove k from the empty base.
    let mut t = r0.txn();
    t.insert(k, 1);
    assert_eq!(t.remove(k), Some(1));
    assert!(t.is_empty());
    let r1 = t.commit();
    r1.notify_changes_since(&r0); // None -> None: fires nothing
    assert!(
      !w_quiet.block_wait_timeout(QUIET),
      "a net-empty no-op publishes nothing and must stay quiet"
    );

    // A real insert against the (still-empty) r1 must wake the watch armed on r0.
    let mut t2 = r1.txn();
    t2.insert(k, 9);
    let r2 = t2.commit();
    r2.notify_changes_since(&r1); // empty -> non-empty: fires r1.empty (== r0.empty)
    assert!(
      w_fire.block_wait_timeout(FIRED),
      "a real insert must wake the watch armed on the original empty version"
    );
  }

  // A deep NODE chain: keys "a", "aa", "aaa", ... — each one component longer gives an
  // N-node chain. These tests isolate the publish-time NOTIFY walk's stack usage:
  //
  // - The chain is BUILT on a large-stack thread, because the crate's `insert` (and,
  //   separately, the chain's recursive `Drop`) recurse on node-depth — neither is
  //   what is under test here, so both are given headroom.
  // - The `notify_changes_since` under test runs on a deliberately SMALL stack, where
  //   a recursive collect walk of this depth would overflow but the iterative one
  //   (heap `Vec` stack, ~constant native stack) completes. This is the actual guard:
  //   the notify walk adds no node-depth recursion of its own.
  // - The deep trees are dropped on a large-stack thread, so the recursive `Drop`
  //   (a pre-existing structural property, out of scope here) cannot confound the
  //   small-stack notify assertion.
  //
  // N is far deeper than the small notify stack could survive recursively, yet small
  // enough that the O(N^2) build stays fast.
  const DEEP_N: usize = 6_000;
  // Ample headroom for the recursive `insert`/`Drop` on the chain.
  const BIG_STACK: usize = 64 * 1024 * 1024;
  // Small enough that a depth-`DEEP_N` recursive collect walk (frames well over 100
  // bytes each → far more than this) would overflow it; the iterative walk uses the
  // heap, so it is unaffected.
  const SMALL_STACK: usize = 128 * 1024;

  fn on_stack<T: Send + 'static>(stack: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
      .stack_size(stack)
      .spawn(f)
      .expect("spawn helper thread")
      .join()
      .expect("helper thread")
  }

  fn build_deep_chain(n: usize) -> Trie {
    on_stack(BIG_STACK, move || {
      let mut t = Radix::<u8, u32>::new().txn();
      let mut key: Vec<u8> = Vec::with_capacity(n);
      for i in 0..n {
        key.push(b'a');
        t.insert(key.as_slice(), i as u32);
      }
      t.commit()
    })
  }

  // Drops a deep tree on a large-stack thread, so its recursive `Drop` cannot
  // overflow the (small) test stack and confound the assertion under test.
  fn drop_deep(tree: Trie) {
    on_stack(BIG_STACK, move || drop(tree));
  }

  #[test]
  #[cfg_attr(miri, ignore = "deep chain is prohibitively slow under miri")]
  fn deep_clear_notifies_without_overflow() {
    // The giant-stack helper threads (BIG_STACK) are unreliable under sanitizer
    // runtimes — their shadow mappings cannot host such stacks — and this test
    // proves the walk is iterative, not thread safety (ci/sanitizer.sh sets this).
    if std::env::var_os("IRADIX_SANITIZER").is_some() {
      return;
    }
    // A deep Some -> None transition (clear the whole trie) fires the removed
    // subtree. `clear`/`commit` do not recurse on depth, so the only node-depth walk
    // is the NOTIFY collect — run it on a small stack to prove it is iterative.
    let base = build_deep_chain(DEEP_N);
    // The root node is the shallowest; an empty-key prefix watch covers the whole
    // trie and fires on the root's removal.
    let w = base.watch_prefix(b"".as_slice());

    let mut t = base.txn();
    t.clear();
    let r1 = t.commit();

    let base_for_notify = base.clone();
    // Notify on a SMALL stack: a recursive collect of this depth would overflow here.
    on_stack(SMALL_STACK, move || {
      r1.notify_changes_since(&base_for_notify);
      drop(r1); // r1 is shallow (empty), cheap to drop here
    });

    assert!(
      w.block_wait_timeout(FIRED),
      "clearing a deep trie must notify without overflowing"
    );
    drop_deep(base);
  }

  #[test]
  #[cfg_attr(miri, ignore = "deep chain is prohibitively slow under miri")]
  fn deep_changed_path_notifies() {
    // Skipped under sanitizer runtimes for the same giant-stack reason as
    // `deep_clear_notifies_without_overflow`.
    if std::env::var_os("IRADIX_SANITIZER").is_some() {
      return;
    }
    // Changing the DEEPEST value forces the collect Pair walk all the way down the
    // chain; a watch on the deepest key must fire, proving the diff descends to full
    // depth without recursion-driven overflow.
    let base = build_deep_chain(DEEP_N);
    let deepest: Vec<u8> = vec![b'a'; DEEP_N];
    // Arming is iterative (`watch_slot` loops), so it is fine on the small/default stack.
    let w = base.watch(deepest.as_slice());

    // `insert` recurses on depth, so the deep mutation + commit run on a large stack.
    let r1 = {
      let base = base.clone();
      let deepest = deepest.clone();
      on_stack(BIG_STACK, move || {
        let mut t = base.txn();
        assert_eq!(t.insert(deepest.as_slice(), 7), Some((DEEP_N - 1) as u32));
        t.commit()
      })
    };

    let base_for_notify = base.clone();
    // Notify on a SMALL stack: the iterative Pair descent to the deepest node must
    // complete where a recursive one would overflow.
    let r1 = on_stack(SMALL_STACK, move || {
      r1.notify_changes_since(&base_for_notify);
      r1 // hand r1 back so it is dropped on a large stack, not here
    });

    assert!(
      w.block_wait_timeout(FIRED),
      "changing the deepest value must notify without overflowing"
    );
    drop_deep(base);
    drop_deep(r1);
  }

  #[test]
  fn watch_fires_on_delete_exact_leaf_and_sibling_stays_quiet() {
    let r0 = build([(b"a", 1), (b"b", 2)]);
    let wa = r0.watch(b"a".as_slice());
    let wb = r0.watch(b"b".as_slice());
    let mut t = r0.txn();
    assert!(t.delete_exact(b"a".as_slice()));
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(wa.block_wait_timeout(FIRED));
    assert!(!wb.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_fires_on_delete_exact_internal_and_recompressed_descendant_stays_quiet() {
    // Deleting "a" merges "a" + "bc" into "abc" while reusing the "abc" node:
    // watch on "a" fires, while watches on "abc" and untouched sibling "b" stay quiet.
    let r0 = build([(b"a", 1), (b"abc", 3), (b"b", 2)]);
    let wa = r0.watch(b"a".as_slice());
    let wabc = r0.watch(b"abc".as_slice());
    let wb = r0.watch(b"b".as_slice());
    let mut t = r0.txn();
    assert!(t.delete_exact(b"a".as_slice()));
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(wa.block_wait_timeout(FIRED));
    assert!(!wabc.block_wait_timeout(QUIET));
    assert!(!wb.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_fires_on_delete_exact_internal_multi_child_descendants_stay_quiet() {
    let r0 = build([(b"a", 1), (b"ab", 2), (b"ac", 3)]);
    let wa = r0.watch(b"a".as_slice());
    let wab = r0.watch(b"ab".as_slice());
    let wac = r0.watch(b"ac".as_slice());
    let mut t = r0.txn();
    assert!(t.delete_exact(b"a".as_slice()));
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(wa.block_wait_timeout(FIRED));
    assert!(!wab.block_wait_timeout(QUIET));
    assert!(!wac.block_wait_timeout(QUIET));
  }

  #[test]
  fn watch_fires_on_delete_exact_sole_root_key_and_noop_stays_quiet() {
    let r0 = build([(b"", 1)]);
    let w_noop = r0.watch(b"".as_slice());
    let mut t_noop = r0.txn();
    assert!(!t_noop.delete_exact(b"missing".as_slice()));
    let r0_same = t_noop.commit();
    r0_same.notify_changes_since(&r0);
    assert!(!w_noop.block_wait_timeout(QUIET));

    let w_del = r0.watch(b"".as_slice());
    let mut t = r0.txn();
    assert!(t.delete_exact(b"".as_slice()));
    let r1 = t.commit();
    assert!(r1.is_empty());
    r1.notify_changes_since(&r0);
    assert!(w_del.block_wait_timeout(FIRED));
  }

  #[test]
  #[cfg_attr(miri, ignore = "multi-thread barrier race loop")]
  fn watch_slot_concurrent_listen_and_fire() {
    use std::sync::Barrier;

    const ROUNDS: usize = 512;
    let slots: Vec<WatchSlot> = (0..ROUNDS).map(|_| WatchSlot::new()).collect();
    let barrier = Barrier::new(3);

    std::thread::scope(|s| {
      for _ in 0..2 {
        let slots = &slots;
        let barrier = &barrier;
        s.spawn(move || {
          for slot in slots {
            barrier.wait();
            if let Some(listener) = slot.listen() {
              assert!(
                listener.wait_timeout(FIRED).is_some(),
                "a concurrent listen/fire race must never lose a wakeup"
              );
            }
          }
        });
      }
      {
        let slots = &slots;
        let barrier = &barrier;
        s.spawn(move || {
          for slot in slots {
            barrier.wait();
            slot.fire();
          }
        });
      }
    });
  }
}

// Async, runtime-agnostic timeout via agnostic-lite's `RuntimeLite` (here the tokio
// backend): `changed_timeout` resolves `Ok` on a published change, `Err(Elapsed)`
// once the budget elapses.
#[cfg(all(feature = "tokio", feature = "std"))]
mod async_timeout {
  use super::*;
  use crate::TokioRuntime;
  use std::time::Duration;

  #[tokio::test]
  async fn changed_timeout_ok_on_change() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    assert!(
      w.changed_timeout::<TokioRuntime>(Duration::from_secs(2))
        .await
        .is_ok()
    );
  }

  #[tokio::test]
  async fn changed_timeout_elapses_when_quiet() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    // Nothing is published, so the watch never fires and the timeout elapses.
    assert!(
      w.changed_timeout::<TokioRuntime>(Duration::from_millis(50))
        .await
        .is_err()
    );
  }

  #[tokio::test]
  async fn changed_timeout_ok_when_already_resolved() {
    // A node replaced before arming yields an already-resolved `Watch`; the timeout
    // must return `Ok` immediately rather than waiting out the budget.
    let r0 = build([(b"a", 1)]);
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    let w = r0.watch(b"a".as_slice()); // sticky flag already set → already-resolved
    assert!(
      w.changed_timeout::<TokioRuntime>(Duration::from_millis(50))
        .await
        .is_ok()
    );
  }

  // Building the future must NOT touch the runtime: construct it with no runtime
  // context active, then drive it inside `block_on`. An eager `R::timeout` would
  // panic here for tokio.
  #[test]
  fn changed_timeout_lazy_constructed_outside_runtime() {
    let r0 = build([(b"a", 1)]);
    let w = r0.watch(b"a".as_slice());
    let mut t = r0.txn();
    t.insert(b"a".as_slice(), 2);
    let r1 = t.commit();
    r1.notify_changes_since(&r0);
    // No tokio runtime is active here; constructing the future must not panic.
    let fut = w.changed_timeout::<TokioRuntime>(Duration::from_secs(2));
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(fut).is_ok());
  }
}

#[test]
fn upsert_with_all_transitions_sharing_and_unique_move() {
  use std::sync::Arc as StdArc;

  // Empty trie None -> None stays empty and canonical.
  let base: Radix<u8, StdArc<Vec<u32>>> = Radix::new();
  let mut t = base.txn();
  t.upsert_with(b"missing".as_slice(), |old| {
    assert!(old.is_none());
    None
  });
  assert!(t.is_empty());

  // None -> Some inserts new keys and splits edges cleanly.
  t.upsert_with(b"alpha".as_slice(), |_| Some(StdArc::new(std::vec![1])));
  t.upsert_with(b"alpine".as_slice(), |_| Some(StdArc::new(std::vec![2])));
  t.upsert_with(b"beta".as_slice(), |_| Some(StdArc::new(std::vec![3])));
  let r1 = t.commit();
  assert_eq!(r1.len(), 3);
  assert!(r1.is_canonical());

  // None -> None on deep missing and mid-edge keys preserves structural sharing verbatim.
  let mut t2 = r1.txn();
  t2.upsert_with(b"alp".as_slice(), |old| {
    assert!(old.is_none());
    None
  });
  t2.upsert_with(b"alpha/deep".as_slice(), |old| {
    assert!(old.is_none());
    None
  });
  t2.upsert_with(b"gamma".as_slice(), |old| {
    assert!(old.is_none());
    None
  });
  let r1_same = t2.commit();
  assert!(NodeArc::ptr_eq(
    &r1.edge_child(&b'a').unwrap(),
    &r1_same.edge_child(&b'a').unwrap()
  ));
  assert!(NodeArc::ptr_eq(
    &r1.edge_child(&b'b').unwrap(),
    &r1_same.edge_child(&b'b').unwrap()
  ));

  // Some -> Some on shared node isolates r1, then repeated update on the now-unique
  // working leaf moves `StdArc` with strong_count == 1 (zero clone!).
  let mut t3 = r1.txn();
  t3.upsert_with(b"alpha".as_slice(), |old| {
    let mut arc = old.unwrap();
    StdArc::make_mut(&mut arc).push(10);
    Some(arc)
  });
  t3.upsert_with(b"alpha".as_slice(), |old| {
    let mut arc = old.unwrap();
    assert_eq!(StdArc::strong_count(&arc), 1);
    StdArc::make_mut(&mut arc).push(20);
    Some(arc)
  });
  // Some -> None removes and re-compresses.
  t3.upsert_with(b"alpine".as_slice(), |old| {
    assert_eq!(old.unwrap().as_slice(), &[2]);
    None
  });
  let r2 = t3.commit();

  assert_eq!(r1.get(b"alpha".as_slice()).unwrap().as_slice(), &[1]);
  assert_eq!(r1.get(b"alpine".as_slice()).unwrap().as_slice(), &[2]);
  assert_eq!(
    r2.get(b"alpha".as_slice()).unwrap().as_slice(),
    &[1, 10, 20]
  );
  assert_eq!(r2.get(b"alpine".as_slice()), None);
  assert_eq!(r2.len(), 2);
  assert_eq!(r2.count_values(), 2);
  assert!(r2.is_canonical());
  // Untouched sibling subtree `b` remains physically shared.
  assert!(NodeArc::ptr_eq(
    &r1.edge_child(&b'b').unwrap(),
    &r2.edge_child(&b'b').unwrap()
  ));

  // Verify unsync::Radix::upsert_with parity.
  let mut u: crate::unsync::Radix<u8, u32> = crate::unsync::Radix::new();
  u.upsert_with(b"k".as_slice(), |_| None);
  assert!(u.is_empty());
  u.upsert_with(b"k".as_slice(), |_| Some(7));
  u.upsert_with(b"k".as_slice(), |v| Some(v.unwrap() + 1));
  assert_eq!(u.get(b"k".as_slice()), Some(&8));
  u.upsert_with(b"k".as_slice(), |_| None);
  assert!(u.is_empty());
}

#[cfg(feature = "watch")]
#[test]
fn lazy_watch_slot_fires_on_upsert_with_and_stays_quiet_on_noop() {
  let r0 = build([(b"a", 1), (b"b", 2)]);

  // No-op upsert_with (None -> None) must NOT fire watches.
  let w_noop = r0.watch(b"a".as_slice());
  let mut t0 = r0.txn();
  t0.upsert_with(b"missing".as_slice(), |_| None);
  let r0_same = t0.commit();
  r0_same.notify_changes_since(&r0);
  #[cfg(feature = "std")]
  assert!(!w_noop.block_wait_timeout(std::time::Duration::ZERO));
  #[cfg(not(feature = "std"))]
  let _ = w_noop;

  // In-place Some -> Some upsert_with DOES fire the watched key's slot, while
  // untouched sibling `b` stays quiet and unwatched nodes fire without allocating.
  let w_a = r0.watch(b"a".as_slice());
  let w_b = r0.watch(b"b".as_slice());
  let mut t1 = r0.txn();
  t1.upsert_with(b"a".as_slice(), |v| Some(v.unwrap() + 10));
  let r1 = t1.commit();
  r1.notify_changes_since(&r0);
  assert_eq!(r1.get(b"a".as_slice()), Some(&11));
  #[cfg(feature = "std")]
  {
    assert!(w_a.block_wait_timeout(std::time::Duration::ZERO));
    assert!(!w_b.block_wait_timeout(std::time::Duration::ZERO));
  }
  #[cfg(not(feature = "std"))]
  let _ = (w_a, w_b);
}

#[cfg(feature = "watch")]
#[test]
fn watch_slot_fire_idempotent_unwatched_and_watched() {
  // Firing an unwatched slot twice is a no-op on the second call and stays fired.
  let unwatched = WatchSlot::new();
  unwatched.fire();
  unwatched.fire();
  assert!(unwatched.listen().is_none());

  // Arming two listeners shares the lazily allocated Event; firing twice is idempotent.
  let watched = WatchSlot::new();
  let l1 = watched.listen().expect("first listener armed");
  let l2 = watched.listen().expect("second listener reuses event");
  watched.fire();
  watched.fire();
  assert!(watched.listen().is_none());
  drop((l1, l2));
}

#[derive(Debug)]
struct CountingVal {
  val: u32,
  clones: std::sync::Arc<core::sync::atomic::AtomicUsize>,
}

impl CountingVal {
  fn new(val: u32, clones: &std::sync::Arc<core::sync::atomic::AtomicUsize>) -> Self {
    Self {
      val,
      clones: std::sync::Arc::clone(clones),
    }
  }
}

impl Clone for CountingVal {
  fn clone(&self) -> Self {
    self
      .clones
      .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    Self {
      val: self.val,
      clones: std::sync::Arc::clone(&self.clones),
    }
  }
}

#[test]
fn delete_exact_zero_clones_shared_internal_leaf_and_root() {
  use core::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
  use std::sync::Arc as StdArc;

  let clones = StdArc::new(AtomicUsize::new(0));
  let cv = |v: u32| CountingVal::new(v, &clones);

  // Empty trie misses cleanly.
  let empty: Radix<u8, CountingVal> = Radix::new();
  let mut t = empty.txn();
  assert!(!t.delete_exact(b"missing".as_slice()));
  assert!(!t.delete_exact(b"".as_slice()));
  assert!(t.is_empty());

  // Sole empty root key deleted from shared snapshot with zero value clones.
  t.insert(b"".as_slice(), cv(1));
  let solo_root = t.commit();
  let mut t = solo_root.txn();
  assert!(t.delete_exact(b"".as_slice()));
  let after_solo = t.commit();
  assert!(after_solo.is_empty());
  assert_eq!(solo_root.get(b"".as_slice()).unwrap().val, 1);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Root key with surviving children deleted from shared snapshot with zero value clones.
  let root_with_children = {
    let mut t = Radix::<u8, CountingVal>::new().txn();
    t.insert(b"".as_slice(), cv(10));
    t.insert(b"a".as_slice(), cv(11));
    t.insert(b"b".as_slice(), cv(12));
    t.commit()
  };
  let mut t = root_with_children.txn();
  assert!(t.delete_exact(b"".as_slice()));
  let after_root = t.commit();
  assert!(after_root.get(b"".as_slice()).is_none());
  assert_eq!(after_root.get(b"a".as_slice()).unwrap().val, 11);
  assert_eq!(after_root.get(b"b".as_slice()).unwrap().val, 12);
  assert_eq!(after_root.len(), 2);
  assert_eq!(after_root.count_values(), 2);
  assert!(after_root.is_canonical());
  assert_eq!(root_with_children.get(b"".as_slice()).unwrap().val, 10);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Shared internal node with 2 surviving children: zero clones of discarded or child V.
  let multi = {
    let mut t = Radix::<u8, CountingVal>::new().txn();
    t.insert(b"a".as_slice(), cv(1));
    t.insert(b"ab".as_slice(), cv(2));
    t.insert(b"ac".as_slice(), cv(3));
    t.insert(b"z".as_slice(), cv(9));
    t.commit()
  };
  // Missing keys on shared snapshot preserve structural sharing and clone nothing.
  let mut t_miss = multi.txn();
  assert!(!t_miss.delete_exact(b"".as_slice()));
  assert!(!t_miss.delete_exact(b"nope".as_slice()));
  assert!(!t_miss.delete_exact(b"ax".as_slice()));
  assert!(!t_miss.delete_exact(b"ab/deep".as_slice()));
  let multi_same = t_miss.commit();
  assert!(NodeArc::ptr_eq(
    &multi.edge_child(&b'a').unwrap(),
    &multi_same.edge_child(&b'a').unwrap()
  ));
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  let mut t = multi.txn();
  assert!(t.delete_exact(b"a".as_slice()));
  let after_multi = t.commit();
  assert!(after_multi.get(b"a".as_slice()).is_none());
  assert_eq!(after_multi.get(b"ab".as_slice()).unwrap().val, 2);
  assert_eq!(after_multi.get(b"ac".as_slice()).unwrap().val, 3);
  assert_eq!(after_multi.get(b"z".as_slice()).unwrap().val, 9);
  assert_eq!(after_multi.len(), 3);
  assert_eq!(after_multi.count_values(), 3);
  assert!(after_multi.is_canonical());
  assert!(NodeArc::ptr_eq(
    &multi.edge_child(&b'z').unwrap(),
    &after_multi.edge_child(&b'z').unwrap()
  ));
  assert_eq!(multi.get(b"a".as_slice()).unwrap().val, 1);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Deleting an already-valueless split node ("a" in after_multi) returns false with 0 clones.
  let mut t_valueless = after_multi.txn();
  assert!(!t_valueless.delete_exact(b"a".as_slice()));
  let after_valueless = t_valueless.commit();
  assert!(NodeArc::ptr_eq(
    &after_multi.edge_child(&b'a').unwrap(),
    &after_valueless.edge_child(&b'a').unwrap()
  ));
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Shared internal node with 1 surviving child: edge re-compresses with 0 value clones.
  let single_child = {
    let mut t = Radix::<u8, CountingVal>::new().txn();
    t.insert(b"a".as_slice(), cv(1));
    t.insert(b"abc".as_slice(), cv(2));
    t.commit()
  };
  let mut t = single_child.txn();
  assert!(t.delete_exact(b"a".as_slice()));
  let after_single = t.commit();
  assert!(after_single.get(b"a".as_slice()).is_none());
  assert_eq!(after_single.get(b"abc".as_slice()).unwrap().val, 2);
  assert_eq!(after_single.len(), 1);
  assert_eq!(after_single.count_values(), 1);
  assert!(after_single.is_canonical());
  assert_eq!(single_child.get(b"a".as_slice()).unwrap().val, 1);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Shared pure leaf under a valueless split node: unlinked directly, re-compressed, 0 clones.
  let split_leaves = {
    let mut t = Radix::<u8, CountingVal>::new().txn();
    t.insert(b"ab/x".as_slice(), cv(1));
    t.insert(b"ab/y".as_slice(), cv(2));
    t.commit()
  };
  let mut t = split_leaves.txn();
  assert!(t.delete_exact(b"ab/x".as_slice()));
  let after_leaf = t.commit();
  assert!(after_leaf.get(b"ab/x".as_slice()).is_none());
  assert_eq!(after_leaf.get(b"ab/y".as_slice()).unwrap().val, 2);
  assert_eq!(after_leaf.len(), 1);
  assert_eq!(after_leaf.count_values(), 1);
  assert!(after_leaf.is_canonical());
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Unique (unshared) in-place delete_exact covers get_mut branches (hit, miss, re-compress).
  let mut uniq = Radix::<u8, CountingVal>::new().txn();
  uniq.insert(b"p".as_slice(), cv(1));
  uniq.insert(b"p/a".as_slice(), cv(2));
  uniq.insert(b"p/b".as_slice(), cv(3));
  assert!(!uniq.delete_exact(b"p/missing".as_slice()));
  assert!(uniq.delete_exact(b"p".as_slice()));
  assert!(uniq.delete_exact(b"p/a".as_slice()));
  assert!(uniq.delete_exact(b"p/b".as_slice()));
  assert!(uniq.is_empty());
  assert!(uniq.is_canonical());
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);
}

#[test]
fn delete_exact_panic_safety_on_shared_retained_ancestor() {
  let source: Radix<KeyBomb, ValBomb> = {
    let mut t = Radix::<KeyBomb, ValBomb>::new().txn();
    t.insert(&key(&[1]), ValBomb(1));
    t.insert(&key(&[1, 2]), ValBomb(2));
    t.insert(&key(&[1, 2, 3]), ValBomb(3));
    t.commit()
  };

  // Panicking on COW of retained ancestor `[1]`'s value leaves txn untouched.
  let mut t = source.txn();
  VAL_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| t.delete_exact(key(&[1, 2]).as_slice())));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r.is_err());
  assert_eq!(t.len(), 3);
  assert_eq!(t.count_values(), 3);
  assert_eq!(t.get(key(&[1]).as_slice()), Some(&ValBomb(1)));
  assert_eq!(t.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));
  assert_eq!(t.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(3)));

  // Panicking on COW label clone in `delete_exact` leaves txn untouched.
  let mut t2 = source.txn();
  KEY_FUSE.with(|c| c.set(Some(0)));
  let r = catch_unwind(AssertUnwindSafe(|| {
    t2.delete_exact(key(&[1, 2, 3]).as_slice())
  }));
  KEY_FUSE.with(|c| c.set(None));
  assert!(r.is_err());
  assert_eq!(t2.len(), 3);
  assert_eq!(t2.count_values(), 3);
  assert_eq!(t2.get(key(&[1, 2, 3]).as_slice()), Some(&ValBomb(3)));
}

#[test]
fn upsert_with_all_branches_single_clone_and_panic_safety() {
  use core::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
  use std::sync::Arc as StdArc;

  let clones = StdArc::new(AtomicUsize::new(0));
  let cv = |v: u32| CountingVal::new(v, &clones);

  // Build trie with split node "alp" (children "ha", "ine") and edge "beta".
  let base = {
    let mut t = Radix::<u8, CountingVal>::new().txn();
    t.upsert_with(b"alpha".as_slice(), |_| Some(cv(1)));
    t.upsert_with(b"alpine".as_slice(), |_| Some(cv(2)));
    t.upsert_with(b"beta".as_slice(), |_| Some(cv(3)));
    t.commit()
  };

  // Mid-edge miss (None -> None) preserves structural sharing verbatim.
  let mut t_noop = base.txn();
  t_noop.upsert_with(b"alx".as_slice(), |old| {
    assert!(old.is_none());
    None
  });
  let base_same = t_noop.commit();
  assert!(NodeArc::ptr_eq(
    &base.edge_child(&b'a').unwrap(),
    &base_same.edge_child(&b'a').unwrap()
  ));

  // Existing valueless split node ("alp"): None -> Some inserts onto it.
  // Mid-edge prefix split ("be", key_rest.is_empty()) and diverging split
  // where new_leaf < old_child ("bale", 'a' < 'e').
  let mut t = base.txn();
  t.upsert_with(b"alp".as_slice(), |old| {
    assert!(old.is_none());
    Some(cv(10))
  });
  t.upsert_with(b"be".as_slice(), |old| {
    assert!(old.is_none());
    Some(cv(20))
  });
  t.upsert_with(b"bale".as_slice(), |old| {
    assert!(old.is_none());
    Some(cv(30))
  });
  let r1 = t.commit();
  assert_eq!(r1.len(), 6);
  assert_eq!(r1.count_values(), 6);
  assert!(r1.is_canonical());
  assert_eq!(r1.get(b"alp".as_slice()).unwrap().val, 10);
  assert_eq!(r1.get(b"be".as_slice()).unwrap().val, 20);
  assert_eq!(r1.get(b"bale".as_slice()).unwrap().val, 30);

  // Shared target Some -> Some and Some -> None must clone the old value ONCE (for f),
  // never a second time inside `make_mut`.
  clones.store(0, AtomicOrdering::Relaxed);
  let mut t_rep = base.txn();
  t_rep.upsert_with(b"beta".as_slice(), |old| {
    let old = old.unwrap();
    assert_eq!(old.val, 3);
    Some(cv(33))
  });
  let r_rep = t_rep.commit();
  assert_eq!(r_rep.get(b"beta".as_slice()).unwrap().val, 33);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 1);

  // Shared parent normalization on Some -> None (fresh txn from shared `base`).
  clones.store(0, AtomicOrdering::Relaxed);
  let mut t_rem = base.txn();
  t_rem.upsert_with(b"alpine".as_slice(), |old| {
    assert_eq!(old.unwrap().val, 2);
    None
  });
  let r_rem = t_rem.commit();
  assert!(r_rem.get(b"alpine".as_slice()).is_none());
  assert_eq!(r_rem.get(b"alpha".as_slice()).unwrap().val, 1);
  assert_eq!(r_rem.len(), 2);
  assert_eq!(r_rem.count_values(), 2);
  assert!(r_rem.is_canonical());
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 1);

  // Panic in callback `f(Some(old))` on unique leaf must keep trie canonical, `len`
  // accurate, and `minimum()` functional (no dangling valueless leaf).
  let mut t_panic: Txn<u8, u32> = Radix::new().txn();
  t_panic.insert(b"a/x".as_slice(), 1);
  t_panic.insert(b"a/y".as_slice(), 2);
  t_panic.insert(b"b".as_slice(), 3);
  let res = catch_unwind(AssertUnwindSafe(|| {
    t_panic.upsert_with(b"a/x".as_slice(), |_| panic!("callback failed"));
  }));
  assert!(res.is_err());
  assert_eq!(t_panic.len(), 2);
  assert_eq!(t_panic.count_values(), 2);
  assert!(t_panic.is_canonical());
  let after_panic = t_panic.commit();
  assert_eq!(after_panic.minimum(), Some((bytes(b"a/y"), &2)));

  // Panic in shared ancestor `make_mut` during upsert_with must leave `len` untouched.
  let shared_bomb: Radix<KeyBomb, ValBomb> = {
    let mut t = Radix::<KeyBomb, ValBomb>::new().txn();
    t.insert(&key(&[1]), ValBomb(1));
    t.insert(&key(&[1, 2]), ValBomb(2));
    t.commit()
  };
  let mut t_b1 = shared_bomb.txn();
  // Clone 0 is `old = ValBomb(2).clone()` for `f`; clone 1 is retained ancestor `[1]`'s `make_mut`.
  VAL_FUSE.with(|c| c.set(Some(1)));
  let r1 = catch_unwind(AssertUnwindSafe(|| {
    t_b1.upsert_with(key(&[1, 2]).as_slice(), |_| None);
  }));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r1.is_err());
  assert_eq!(t_b1.len(), 2);
  assert_eq!(t_b1.count_values(), 2);
  assert_eq!(t_b1.get(key(&[1, 2]).as_slice()), Some(&ValBomb(2)));

  let mut t_b2 = shared_bomb.txn();
  // Clone 0 is `[1, 2]`'s `make_mut` (which succeeds and returns Inserted); clone 1 is
  // retained ancestor `[1]`'s `make_mut` — panicking there must leave `len` untouched.
  VAL_FUSE.with(|c| c.set(Some(1)));
  let r2 = catch_unwind(AssertUnwindSafe(|| {
    t_b2.upsert_with(key(&[1, 2, 3]).as_slice(), |_| Some(ValBomb(3)));
  }));
  VAL_FUSE.with(|c| c.set(None));
  assert!(r2.is_err());
  assert_eq!(t_b2.len(), 2);
  assert_eq!(t_b2.count_values(), 2);
  assert_eq!(t_b2.get(key(&[1, 2, 3]).as_slice()), None);
}

struct CellKey(Vec<Cell<u8>>);

impl RadixKey for CellKey {
  type Component<'a>
    = &'a Cell<u8>
  where
    Self: 'a;
  type Owned = u8;
  type Iter<'a>
    = core::slice::Iter<'a, Cell<u8>>
  where
    Self: 'a;

  fn components(&self) -> Self::Iter<'_> {
    self.0.iter()
  }

  fn to_owned(c: Self::Component<'_>) -> Self::Owned {
    c.get()
  }

  fn compare(owned: &Self::Owned, walked: Self::Component<'_>) -> core::cmp::Ordering {
    owned.cmp(&walked.get())
  }
}

#[test]
fn upsert_with_snapshots_key_before_callback_mutation_and_empty_key_on_empty_trie() {
  // Empty key on an empty trie via upsert_with (covers both `label.is_empty()` and non-empty).
  let mut t_empty: Txn<u8, u32> = Radix::new().txn();
  t_empty.upsert_with(b"".as_slice(), |old| {
    assert!(old.is_none());
    Some(42)
  });
  let r_empty = t_empty.commit();
  assert_eq!(r_empty.len(), 1);
  assert_eq!(r_empty.get(b"".as_slice()), Some(&42));
  assert!(r_empty.is_canonical());

  // Empty trie with a Cell-backed key mutated inside `f(None)` keeps the pre-callback key.
  let mut t_cell_empty: Txn<u8, u32> = Radix::new().txn();
  let q_empty = CellKey(vec![Cell::new(7)]);
  t_cell_empty.upsert_with(&q_empty, |old| {
    assert!(old.is_none());
    q_empty.0[0].set(99);
    Some(70)
  });
  let r_cell_empty = t_cell_empty.commit();
  assert_eq!(r_cell_empty.get([7u8].as_slice()), Some(&70));
  assert_eq!(r_cell_empty.get([99u8].as_slice()), None);
  assert!(r_cell_empty.is_canonical());

  // Missing-edge insertion: callback mutating borrowed Cell query from [2] to [0] or [1]
  // must not corrupt child ordering [1, 2, 3] or clobber existing key [1].
  let base = build([(&[1u8], 10), (&[3u8], 30)]);
  let mut t = base.txn();
  let q = CellKey(vec![Cell::new(2)]);
  t.upsert_with(&q, |old| {
    assert!(old.is_none());
    q.0[0].set(0);
    Some(20)
  });
  let r = t.commit();
  assert_eq!(r.len(), 3);
  assert_eq!(r.count_values(), 3);
  assert!(r.is_canonical());
  assert_eq!(r.get([1u8].as_slice()), Some(&10));
  assert_eq!(r.get([2u8].as_slice()), Some(&20));
  assert_eq!(r.get([3u8].as_slice()), Some(&30));
  assert_eq!(r.get([0u8].as_slice()), None);
  assert_eq!(r.values().copied().collect::<Vec<_>>(), vec![10, 20, 30]);

  let mut t_dup = base.txn();
  let q_dup = CellKey(vec![Cell::new(2)]);
  t_dup.upsert_with(&q_dup, |old| {
    assert!(old.is_none());
    q_dup.0[0].set(1);
    Some(20)
  });
  let r_dup = t_dup.commit();
  assert_eq!(r_dup.len(), 3);
  assert_eq!(r_dup.get([1u8].as_slice()), Some(&10));
  assert_eq!(r_dup.get([2u8].as_slice()), Some(&20));
  assert_eq!(r_dup.get([3u8].as_slice()), Some(&30));
  assert!(r_dup.is_canonical());

  // Divergent mid-edge split: callback mutating the divergent component from 4 to 2
  // (matching the old suffix) must not produce duplicate child first components.
  let split_base = build([(&[1u8, 2, 3], 100)]);
  let mut t_split = split_base.txn();
  let q_split = CellKey(vec![Cell::new(1), Cell::new(4)]);
  t_split.upsert_with(&q_split, |old| {
    assert!(old.is_none());
    q_split.0[1].set(2);
    Some(200)
  });
  let r_split = t_split.commit();
  assert_eq!(r_split.len(), 2);
  assert_eq!(r_split.count_values(), 2);
  assert!(r_split.is_canonical());
  assert_eq!(r_split.get([1u8, 2, 3].as_slice()), Some(&100));
  assert_eq!(r_split.get([1u8, 4].as_slice()), Some(&200));
  assert_eq!(r_split.get([1u8, 2].as_slice()), None);
  assert_eq!(
    r_split.values().copied().collect::<Vec<_>>(),
    vec![100, 200]
  );
}

#[derive(Debug)]
struct AliasedAtomicComp(std::sync::Arc<core::sync::atomic::AtomicU8>);

impl AliasedAtomicComp {
  fn new(v: u8) -> Self {
    Self(std::sync::Arc::new(core::sync::atomic::AtomicU8::new(v)))
  }

  fn get(&self) -> u8 {
    self.0.load(core::sync::atomic::Ordering::Relaxed)
  }

  fn set(&self, v: u8) {
    self.0.store(v, core::sync::atomic::Ordering::Relaxed);
  }
}

impl Clone for AliasedAtomicComp {
  fn clone(&self) -> Self {
    Self(std::sync::Arc::clone(&self.0))
  }
}

impl PartialEq for AliasedAtomicComp {
  fn eq(&self, other: &Self) -> bool {
    self.get() == other.get()
  }
}

impl Eq for AliasedAtomicComp {}

impl PartialOrd for AliasedAtomicComp {
  fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for AliasedAtomicComp {
  fn cmp(&self, other: &Self) -> core::cmp::Ordering {
    self.get().cmp(&other.get())
  }
}

#[test]
fn upsert_with_rejects_aliased_owned_component_mutation_before_corrupting_trie() {
  // Missing-edge insertion: [10] and [30] stored; callback mutates aliased owned [20]
  // to [40] (past right neighbor), [5] (before left neighbor), [10], or [30].
  let mut t: Txn<AliasedAtomicComp, u32> = Radix::new().txn();
  t.insert([AliasedAtomicComp::new(10)].as_slice(), 1);
  t.insert([AliasedAtomicComp::new(30)].as_slice(), 3);
  let base = t.commit();

  for mutated in [40u8, 5, 10, 30] {
    let mut txn = base.txn();
    let fresh = AliasedAtomicComp::new(20);
    let key = [fresh.clone()];
    let res = catch_unwind(AssertUnwindSafe(|| {
      txn.upsert_with(key.as_slice(), |old| {
        assert!(old.is_none());
        fresh.set(mutated);
        Some(2)
      });
    }));
    assert!(
      res.is_err(),
      "mutating aliased owned component to {mutated} must be rejected before splice"
    );
    assert_eq!(txn.len(), 2);
    assert_eq!(txn.count_values(), 2);
    assert!(txn.is_canonical());
    assert_eq!(txn.get([AliasedAtomicComp::new(10)].as_slice()), Some(&1));
    assert_eq!(txn.get([AliasedAtomicComp::new(30)].as_slice()), Some(&3));
    assert_eq!(txn.get([AliasedAtomicComp::new(20)].as_slice()), None);
    assert_eq!(txn.values().copied().collect::<Vec<_>>(), vec![1, 3]);
  }

  // Divergent mid-edge split: [1, 3] stored; callback mutates aliased owned [1, 2]
  // to [1, 3] so the divergent component now equals tail[0].
  let mut t2: Txn<AliasedAtomicComp, u32> = Radix::new().txn();
  t2.insert(
    [AliasedAtomicComp::new(1), AliasedAtomicComp::new(3)].as_slice(),
    100,
  );
  let fresh_c2 = AliasedAtomicComp::new(2);
  let split_key = [AliasedAtomicComp::new(1), fresh_c2.clone()];
  let res = catch_unwind(AssertUnwindSafe(|| {
    t2.upsert_with(split_key.as_slice(), |old| {
      assert!(old.is_none());
      fresh_c2.set(3);
      Some(200)
    });
  }));
  assert!(
    res.is_err(),
    "mutating aliased split component to match tail[0] must be rejected"
  );
  assert_eq!(t2.len(), 1);
  assert_eq!(t2.count_values(), 1);
  assert!(t2.is_canonical());
  assert_eq!(
    t2.get([AliasedAtomicComp::new(1), AliasedAtomicComp::new(3)].as_slice()),
    Some(&100)
  );
  assert_eq!(
    t2.get([AliasedAtomicComp::new(1), AliasedAtomicComp::new(2)].as_slice()),
    None
  );
}

// ----- iterator supertraits, Send/Sync, and double-ended coverage ----------

#[test]
fn sync_iterators_are_send_sync_and_minimal_bounds() {
  assert_send::<Values<'_, u8, u32>>();
  assert_sync::<Values<'_, u8, u32>>();
  assert_send::<RevValues<'_, u8, u32>>();
  assert_sync::<RevValues<'_, u8, u32>>();
  assert_send::<Descendants<'_, u8, u32>>();
  assert_sync::<Descendants<'_, u8, u32>>();
  assert_send::<RevDescendants<'_, u8, u32>>();
  assert_sync::<RevDescendants<'_, u8, u32>>();
  assert_send::<Ancestors<'_, u32>>();
  assert_sync::<Ancestors<'_, u32>>();
  assert_send::<PathEntries<'_, u8, u32>>();
  assert_sync::<PathEntries<'_, u8, u32>>();
  assert_send::<Range<'_, u8, u32>>();
  assert_sync::<Range<'_, u8, u32>>();
  assert_send::<RevRange<'_, u8, u32>>();
  assert_sync::<RevRange<'_, u8, u32>>();
  assert_send::<Keys<'_, u8, u32>>();
  assert_sync::<Keys<'_, u8, u32>>();

  struct Opaque;

  fn assert_fused<T: core::iter::FusedIterator>(_: &T) {}
  fn assert_exact<T: ExactSizeIterator>(_: &T) {}
  fn assert_double_ended<T: DoubleEndedIterator>(_: &T) {}
  fn assert_debug<T: core::fmt::Debug>(_: &T) {}

  let _values = |it: Values<'_, Opaque, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
  };
  let _rev_values = |it: RevValues<'_, Opaque, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
  };
  let _desc = |it: Descendants<'_, Opaque, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
  };
  let _rev_desc = |it: RevDescendants<'_, Opaque, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
  };
  let _anc = |it: Ancestors<'_, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_exact(&it);
    assert_double_ended(&it);
  };
  let _path = |it: PathEntries<'_, u8, Opaque>| {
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
  let _rev_range = |it: RevRange<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
  };
  let _keys = |it: Keys<'_, u8, Opaque>| {
    let _ = it.clone();
    assert_fused(&it);
    assert_double_ended(&it);
    assert_debug(&it);
  };
}

#[test]
fn sync_iterators_complete_supertraits_and_txn_parity() {
  let tree = build([
    (b"", 0),
    (b"a", 1),
    (b"ab", 2),
    (b"abc", 3),
    (b"abd", 4),
    (b"b", 5),
    (b"c", 6),
  ]);

  let expected: Vec<(Vec<u8>, u32)> = vec![
    (bytes(b""), 0),
    (bytes(b"a"), 1),
    (bytes(b"ab"), 2),
    (bytes(b"abc"), 3),
    (bytes(b"abd"), 4),
    (bytes(b"b"), 5),
    (bytes(b"c"), 6),
  ];

  // `iter()`, `keys()`, and `for (k, v) in &tree`.
  assert_eq!(
    tree.iter().map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
    expected
  );
  let mut via_for = Vec::new();
  for (k, &v) in &tree {
    via_for.push((k, v));
  }
  assert_eq!(via_for, expected);
  let expected_keys: Vec<Vec<u8>> = expected.iter().map(|(k, _)| k.clone()).collect();
  assert_eq!(tree.keys().collect::<Vec<_>>(), expected_keys);
  assert_eq!(
    tree.keys().rev().collect::<Vec<_>>(),
    expected_keys.iter().cloned().rev().collect::<Vec<_>>()
  );
  let mut keys_it = tree.keys();
  let (k_lo, k_hi) = keys_it.size_hint();
  assert!(k_lo <= expected_keys.len() && expected_keys.len() <= k_hi.unwrap());
  assert_eq!(keys_it.clone().last(), expected_keys.last().cloned());
  assert_eq!(
    keys_it.clone().fold(Vec::new(), |mut a, k| {
      a.push(k);
      a
    }),
    expected_keys
  );
  assert_eq!(
    keys_it.clone().rfold(Vec::new(), |mut a, k| {
      a.push(k);
      a
    }),
    expected_keys.iter().cloned().rev().collect::<Vec<_>>()
  );
  assert_eq!(keys_it.next(), Some(bytes(b"")));
  assert_eq!(keys_it.next_back(), Some(bytes(b"c")));

  // `Values` and `RevValues`: ExactSize, DoubleEnded, fold/rfold, Clone, Debug, Fused.
  let mut vals = tree.values();
  assert_eq!(vals.len(), 7);
  assert_eq!(vals.size_hint(), (7, Some(7)));
  assert_eq!(vals.clone().count(), 7);
  assert_eq!(vals.clone().last(), Some(&6));
  assert_eq!(
    vals.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![0, 1, 2, 3, 4, 5, 6]
  );
  assert!(std::format!("{vals:?}").contains("Values"));
  assert_eq!(vals.next(), Some(&0));
  assert_eq!(vals.next_back(), Some(&6));
  assert_eq!(vals.len(), 5);
  let vals_clone = vals.clone();
  assert_eq!(
    vals.fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![1, 2, 3, 4, 5]
  );
  assert_eq!(
    vals_clone.rfold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![5, 4, 3, 2, 1]
  );

  let mut rvals = tree.values_rev();
  assert_eq!(rvals.len(), 7);
  assert_eq!(rvals.size_hint(), (7, Some(7)));
  assert_eq!(rvals.clone().count(), 7);
  assert!(std::format!("{rvals:?}").contains("RevValues"));
  assert_eq!(rvals.next(), Some(&6));
  assert_eq!(rvals.len(), 6);
  assert_eq!(
    rvals.fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![5, 4, 3, 2, 1, 0]
  );

  // `Ancestors` & `PathEntries` (on both `Radix` and `Txn`).
  let mut anc = tree.ancestors(b"abcd".as_slice());
  assert_eq!(anc.as_slice(), &[&0, &1, &2, &3]);
  assert_eq!(anc.len(), 4);
  assert_eq!(anc.size_hint(), (4, Some(4)));
  assert_eq!(anc.clone().count(), 4);
  assert_eq!(anc.clone().last(), Some(&3));
  assert_eq!(
    anc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![0, 1, 2, 3]
  );
  assert_eq!(
    anc.clone().rfold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![3, 2, 1, 0]
  );
  assert_eq!(anc.clone().nth_back(1), Some(&2));
  assert_eq!(anc.next(), Some(&0));
  assert_eq!(anc.next_back(), Some(&3));
  assert_eq!(anc.as_slice(), &[&1, &2]);
  assert_eq!(anc.len(), 2);
  assert_eq!(anc.nth(1), Some(&2));
  assert_eq!(anc.next(), None);
  assert_eq!(anc.next_back(), None);

  let mut path = tree.walk_path(b"abcd".as_slice());
  assert_eq!(
    path.as_slice().iter().map(|(_, v)| **v).collect::<Vec<_>>(),
    vec![0, 1, 2, 3]
  );
  assert_eq!(path.len(), 4);
  assert_eq!(path.size_hint(), (4, Some(4)));
  assert_eq!(path.clone().count(), 4);
  assert_eq!(path.clone().last(), Some((bytes(b"abc"), &3)));
  assert_eq!(
    path.clone().fold(Vec::new(), |mut a, (_, &v)| {
      a.push(v);
      a
    }),
    vec![0, 1, 2, 3]
  );
  assert_eq!(
    path.clone().rfold(Vec::new(), |mut a, (_, &v)| {
      a.push(v);
      a
    }),
    vec![3, 2, 1, 0]
  );
  assert_eq!(path.clone().nth(2), Some((bytes(b"ab"), &2)));
  assert_eq!(path.clone().nth_back(2), Some((bytes(b"a"), &1)));
  assert_eq!(path.next(), Some((bytes(b""), &0)));
  assert_eq!(path.next_back(), Some((bytes(b"abc"), &3)));
  assert_eq!(path.len(), 2);
  assert_eq!(
    path.as_slice().iter().map(|(_, v)| **v).collect::<Vec<_>>(),
    vec![1, 2]
  );

  let mut path_rev = tree.walk_path_rev(b"abcd".as_slice());
  assert_eq!(
    path_rev
      .as_slice()
      .iter()
      .map(|(_, v)| **v)
      .collect::<Vec<_>>(),
    vec![3, 2, 1, 0]
  );
  assert_eq!(path_rev.next(), Some((bytes(b"abc"), &3)));
  assert_eq!(path_rev.next_back(), Some((bytes(b""), &0)));
  assert_eq!(path_rev.len(), 2);

  // `Txn` read-your-writes for updated `values`, `ancestors`, `walk_path`, `walk_prefix`.
  let mut txn = tree.txn();
  txn.insert(b"abcd".as_slice(), 7);
  assert_eq!(txn.values().len(), 8);
  assert_eq!(txn.values().next_back(), Some(&6));
  assert_eq!(
    txn.ancestors(b"abcd".as_slice()).as_slice(),
    &[&0, &1, &2, &3, &7]
  );
  assert_eq!(
    txn
      .walk_path(b"abcd".as_slice())
      .as_slice()
      .iter()
      .map(|(_, v)| **v)
      .collect::<Vec<_>>(),
    vec![0, 1, 2, 3, 7]
  );
  assert_eq!(
    txn
      .walk_prefix(b"ab".as_slice())
      .rev()
      .map(|(_, &v)| v)
      .collect::<Vec<_>>(),
    vec![4, 7, 3, 2]
  );
  assert_eq!(
    txn
      .walk_prefix_strict(b"ab".as_slice())
      .rev()
      .map(|(_, &v)| v)
      .collect::<Vec<_>>(),
    vec![4, 7, 3]
  );

  // `Descendants`, `RevDescendants`, `Range`, `RevRange` size_hint / fold / rfold / last / Debug / Clone / Fused.
  let desc = tree.descendants(b"a".as_slice());
  let (d_lo, d_hi) = desc.size_hint();
  assert!(d_lo <= 3 && 3 <= d_hi.unwrap());
  assert_eq!(
    desc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![2, 3, 4]
  );
  assert!(std::format!("{desc:?}").contains("Descendants"));

  let rdesc = tree.descendants_rev(b"a".as_slice());
  let (rd_lo, rd_hi) = rdesc.size_hint();
  assert!(rd_lo <= 3 && 3 <= rd_hi.unwrap());
  assert_eq!(
    rdesc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![4, 3, 2]
  );
  assert!(std::format!("{rdesc:?}").contains("RevDescendants"));

  let range = tree.range::<[u8], _>(..);
  assert_eq!(range.clone().last(), Some((bytes(b"c"), &6)));
  assert_eq!(
    range.clone().fold(Vec::new(), |mut a, (k, &v)| {
      a.push((k, v));
      a
    }),
    expected
  );
  assert_eq!(
    range.clone().rfold(Vec::new(), |mut a, (k, &v)| {
      a.push((k, v));
      a
    }),
    expected.iter().cloned().rev().collect::<Vec<_>>()
  );
  assert!(std::format!("{range:?}").contains("Range"));

  let rrange = tree.range_rev::<[u8], _>(..);
  let (rr_lo, rr_hi) = rrange.size_hint();
  assert!(rr_lo <= expected.len() && expected.len() <= rr_hi.unwrap());
  assert_eq!(
    rrange.clone().fold(Vec::new(), |mut a, (k, &v)| {
      a.push((k, v));
      a
    }),
    expected.iter().cloned().rev().collect::<Vec<_>>()
  );
  assert!(std::format!("{rrange:?}").contains("RevRange"));
  assert!(std::format!("{:?}", tree.keys()).contains("Keys"));
  assert!(std::format!("{:?}", tree.ancestors(b"a".as_slice())).contains("Ancestors"));
  assert!(std::format!("{:?}", tree.walk_path(b"a".as_slice())).contains("PathEntries"));
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn sync_double_ended_iterators_match_model(
    entries in prop::collection::vec((key_strategy(), 0u32..1000), 0..if cfg!(miri) { 10 } else { 32 }),
    lo_k in key_strategy(),
    hi_k in key_strategy(),
    lo_kind in 0u8..3,
    hi_kind in 0u8..3,
    directions in prop::collection::vec(any::<bool>(), 0..32),
  ) {
    let trie: Trie = entries.clone().into_iter().collect();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    for (k, v) in entries {
      model.insert(k, v);
    }

    let mut tv = trie.values();
    let mut mv = model.values();
    for &back in &directions {
      prop_assert_eq!(tv.len(), mv.len());
      if back {
        prop_assert_eq!(tv.next_back(), mv.next_back());
      } else {
        prop_assert_eq!(tv.next(), mv.next());
      }
    }
    prop_assert_eq!(tv.copied().collect::<Vec<_>>(), mv.copied().collect::<Vec<_>>());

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
    let expected = model_range(&model, lo, hi);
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
      tr.map(|(k, &v)| (k, v)).collect::<Vec<_>>(),
      mr.collect::<Vec<_>>()
    );
  }
}
