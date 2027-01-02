use super::*;
use crate::{RadixKey, Utf8, node::Link};
use proptest::prelude::*;
use std::{collections::BTreeMap, vec, vec::Vec};

type Trie = Radix<u8, u32>;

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
  assert_send::<Radix<Utf8, std::string::String>>();
  assert_sync::<Radix<Utf8, std::string::String>>();
  assert_send::<Txn<u8, u32>>();
  assert_sync::<Txn<u8, u32>>();
}

// ----- a committed edit yields a NEW tree, leaving the source frozen (persistence) --

#[test]
fn new_is_empty_and_const() {
  let empty: Trie = const { Radix::new() };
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
  let snap = build([(b"a/w", 0), (b"a/x", 1), (b"b/y", 2), (b"b/z", 2)]);
  let (live, _) = one_insert(&snap, b"a/z", 3); // touches only "a"

  let snap_b = snap.edge_child(&b'b').expect("b edge");
  let t_b = live.edge_child(&b'b').expect("b edge");
  assert!(
    Link::ptr_eq(&snap_b, &t_b),
    "the untouched b subtree must be shared"
  );
  let snap_a = snap.edge_child(&b'a').expect("a edge");
  let t_a = live.edge_child(&b'a').expect("a edge");
  assert!(!Link::ptr_eq(&snap_a, &t_a));
}

#[test]
fn txn_unchanged_subtree_is_shared_after_commit() {
  let snap = build([(b"a/x", 1), (b"b/y", 2), (b"b/z", 2)]);
  let mut txn = snap.txn();
  txn.insert(&bytes(b"a/z"), 3); // touches only "a"
  let live = txn.commit();

  let snap_b = snap.edge_child(&b'b').expect("b edge");
  let t_b = live.edge_child(&b'b').expect("b edge");
  assert!(
    Link::ptr_eq(&snap_b, &t_b),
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
  let rev: Vec<u32> = t.values().rev().copied().collect();
  assert_eq!(rev, vec![4, 3, 2, 1]);
  let drev: Vec<u32> = t.descendants(b"a".as_slice()).rev().copied().collect();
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
  // In reverse it yields (key, value) descending.
  let full: Vec<(Vec<u8>, u32)> = t
    .range::<[u8], _>((Bound::Unbounded, Bound::Unbounded))
    .rev()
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
  let rseek = |k: &[u8]| -> Vec<u32> {
    t.range::<[u8], _>((Bound::Unbounded, Bound::Included(k)))
      .rev()
      .map(|(_, v)| *v)
      .collect()
  };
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
    let rev: Vec<u32> = trie.values().rev().copied().collect();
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
  // Edge "[1,2,3]" from the root. Inserting "[1,2,4]" splits it at "[1,2]". A
  // component is cloned for the new key's rest ("[4]"), and in a node that a
  // snapshot shares also for both halves of the label.
  let mut t: Txn<KeyBomb, u32> = Radix::<KeyBomb, u32>::new().txn();
  t.insert(&key(&[1, 2, 3]), 100);
  let snapshot = t.commit();
  let mut t = snapshot.txn();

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
  assert!(Link::ptr_eq(
    &r1.edge_child(&b'a').unwrap(),
    &r1_same.edge_child(&b'a').unwrap()
  ));
  assert!(Link::ptr_eq(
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
  assert!(Link::ptr_eq(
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
  assert!(Link::ptr_eq(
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
  assert!(Link::ptr_eq(
    &multi.edge_child(&b'z').unwrap(),
    &after_multi.edge_child(&b'z').unwrap()
  ));
  assert_eq!(multi.get(b"a".as_slice()).unwrap().val, 1);
  assert_eq!(clones.load(AtomicOrdering::Relaxed), 0);

  // Deleting an already-valueless split node ("a" in after_multi) returns false with 0 clones.
  let mut t_valueless = after_multi.txn();
  assert!(!t_valueless.delete_exact(b"a".as_slice()));
  let after_valueless = t_valueless.commit();
  assert!(Link::ptr_eq(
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
  assert!(Link::ptr_eq(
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
  // accurate, and `minimum()` functional (no dangling valueless leaf). The callback has
  // had the value itself, so the entry is gone.
  let mut t_panic: Txn<u8, String> = Radix::new().txn();
  t_panic.insert(b"a/x".as_slice(), String::from("1"));
  t_panic.insert(b"a/y".as_slice(), String::from("2"));
  t_panic.insert(b"b".as_slice(), String::from("3"));
  let res = catch_unwind(AssertUnwindSafe(|| {
    t_panic.upsert_with(b"a/x".as_slice(), |_| panic!("callback failed"));
  }));
  assert!(res.is_err());
  assert_eq!(t_panic.len(), 2);
  assert_eq!(t_panic.count_values(), 2);
  assert!(t_panic.is_canonical());
  let after_panic = t_panic.commit();
  assert_eq!(
    after_panic.minimum(),
    Some((bytes(b"a/y"), &String::from("2")))
  );

  // Of a number it has had a copy, so nothing has changed.
  let mut t_panic: Txn<u8, u32> = Radix::new().txn();
  t_panic.insert(b"a/x".as_slice(), 1);
  t_panic.insert(b"a/y".as_slice(), 2);
  let res = catch_unwind(AssertUnwindSafe(|| {
    t_panic.upsert_with(b"a/x".as_slice(), |_| panic!("callback failed"));
  }));
  assert!(res.is_err());
  assert!(t_panic.is_canonical());
  assert_eq!((t_panic.len(), t_panic.count_values()), (2, 2));
  assert_eq!(t_panic.get(b"a/x".as_slice()), Some(&1));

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
fn sync_iterators_are_send_and_sync() {
  assert_send::<Values<'_, u8, u32>>();
  assert_sync::<Values<'_, u8, u32>>();
  assert_send::<Iter<'_, u8, u32>>();
  assert_sync::<Iter<'_, u8, u32>>();
  assert_send::<ValuesRange<'_, u8, u32>>();
  assert_sync::<ValuesRange<'_, u8, u32>>();
  assert_send::<Descendants<'_, u8, u32>>();
  assert_sync::<Descendants<'_, u8, u32>>();
  assert_send::<Ancestors<'_, u32>>();
  assert_sync::<Ancestors<'_, u32>>();
  assert_send::<PathEntries<'_, u8, u32>>();
  assert_sync::<PathEntries<'_, u8, u32>>();
  assert_send::<Range<'_, u8, u32>>();
  assert_sync::<Range<'_, u8, u32>>();
  assert_send::<Keys<'_, u8, u32>>();
  assert_sync::<Keys<'_, u8, u32>>();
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

  // `Values`: ExactSize, DoubleEnded, fold/rfold, Clone, Debug, Fused.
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

  let mut rvals = tree.values().rev();
  assert_eq!(rvals.len(), 7);
  assert_eq!(rvals.size_hint(), (7, Some(7)));
  assert_eq!(rvals.clone().count(), 7);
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
  assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&0, &1, &2, &3]);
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
  assert_eq!(anc.clone().collect::<Vec<_>>(), vec![&1, &2]);
  assert_eq!(anc.len(), 2);
  assert_eq!(anc.nth(1), Some(&2));
  assert_eq!(anc.next(), None);
  assert_eq!(anc.next_back(), None);

  let mut path = tree.walk_path(b"abcd".as_slice());
  assert_eq!(
    path.clone().map(|(_, v)| *v).collect::<Vec<_>>(),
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
    path.clone().map(|(_, v)| *v).collect::<Vec<_>>(),
    vec![1, 2]
  );

  let mut path_rev = tree.walk_path(b"abcd".as_slice()).rev();
  assert_eq!(path_rev.next(), Some((bytes(b"abc"), &3)));
  assert_eq!(path_rev.next_back(), Some((bytes(b""), &0)));
  assert_eq!(path_rev.len(), 2);

  // `Txn` read-your-writes for updated `values`, `ancestors`, `walk_path`, `walk_prefix`.
  let mut txn = tree.txn();
  txn.insert(b"abcd".as_slice(), 7);
  assert_eq!(txn.values().len(), 8);
  assert_eq!(txn.values().next_back(), Some(&6));
  assert_eq!(
    txn.ancestors(b"abcd".as_slice()).collect::<Vec<_>>(),
    vec![&0, &1, &2, &3, &7]
  );
  assert_eq!(
    txn
      .walk_path(b"abcd".as_slice())
      .map(|(_, v)| *v)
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

  // `Descendants`, `Range`: size_hint / fold / rfold / last / Debug / Clone / Fused.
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

  let rdesc = tree.descendants(b"a".as_slice()).rev();
  let (rd_lo, rd_hi) = rdesc.size_hint();
  assert!(rd_lo <= 3 && 3 <= rd_hi.unwrap());
  assert_eq!(
    rdesc.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    vec![4, 3, 2]
  );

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

  let rrange = tree.range::<[u8], _>(..).rev();
  let (rr_lo, rr_hi) = rrange.size_hint();
  assert!(rr_lo <= expected.len() && expected.len() <= rr_hi.unwrap());
  assert_eq!(
    rrange.clone().fold(Vec::new(), |mut a, (k, &v)| {
      a.push((k, v));
      a
    }),
    expected.iter().cloned().rev().collect::<Vec<_>>()
  );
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

// ----- edits in place, and transactions ------------------------------------

#[test]
fn a_trie_changes_in_place_and_its_clones_do_not() {
  const EMPTY: Trie = Radix::new();
  let mut t = EMPTY;
  assert_eq!(t.insert(b"abc", 1), None);
  assert_eq!(t.insert(b"abd", 2), None);
  let first = t.clone();
  assert_eq!(t.insert(b"abc", 3), Some(1));
  t.upsert_with(b"b", |old| old.or(Some(4)));
  let second = t.clone();
  assert_eq!(t.remove(b"abd"), Some(2));
  assert!(t.delete_exact(b"b"));
  assert_eq!(t.drain_prefix(b"ab"), [3]);
  assert!(t.is_empty());
  t.insert(b"c", 5);
  t.clear();
  assert_eq!((t.len(), t.count_values()), (0, 0));

  assert!(first.iter().eq([(bytes(b"abc"), &1), (bytes(b"abd"), &2)]));
  let expected = [(bytes(b"abc"), &3), (bytes(b"abd"), &2), (bytes(b"b"), &4)];
  assert!(second.iter().eq(expected));
  assert!(first.is_canonical() && second.is_canonical());
}

#[test]
fn a_transaction_reads_its_own_edits() {
  let base = build([(b"a", 1), (b"ab", 2), (b"b", 3)]);
  let mut txn = base.txn();
  txn.insert(b"abc", 4);
  txn.remove(b"b");

  assert_eq!((txn.len(), txn.is_empty()), (3, false));
  assert_eq!(txn.get(b"abc"), Some(&4));
  assert_eq!(txn.get_ancestor(b"abcd"), Some(&4));
  assert_eq!(txn.minimum(), Some((bytes(b"a"), &1)));
  assert_eq!(txn.maximum(), Some((bytes(b"abc"), &4)));
  assert!(txn.values().eq(&[1, 2, 4]));
  assert!(txn.values().rev().eq(&[4, 2, 1]));
  assert!(txn.keys().eq([bytes(b"a"), bytes(b"ab"), bytes(b"abc")]));
  assert!(txn.descendants(b"a").eq(&[2, 4]));
  assert!(txn.ancestors(b"abc").eq(&[1, 2, 4]));
  let range = txn.range(bytes(b"ab")..);
  assert!(range.eq([(bytes(b"ab"), &2), (bytes(b"abc"), &4)]));
  assert!(txn.walk_path(b"ab").map(|(_, value)| value).eq(&[1, 2]));

  // The trie below has not changed, and is the same after the commit.
  assert_eq!((base.len(), base.get(b"b")), (3, Some(&3)));
  let next = txn.commit();
  assert_eq!((next.len(), next.get(b"b")), (3, None));
}

#[test]
fn a_clone_of_a_transaction_is_a_snapshot() {
  let mut txn = build([(b"a", 1)]).txn();
  txn.insert(b"b", 2);
  let snapshot = txn.clone();
  txn.insert(b"b", 3);
  txn.insert(b"c", 4);
  assert_eq!((snapshot.len(), snapshot.get(b"b")), (2, Some(&2)));
  assert_eq!((txn.len(), txn.get(b"b")), (3, Some(&3)));
}

#[test]
fn a_transaction_can_take_a_trie_over() {
  let trie = build([(b"a/x", 1), (b"a/y", 2)]);
  let node = trie.edge_child(&b'a').expect("a node");
  let txn = Txn::from(trie);
  // The very same node, and only the link in the trie beside this one.
  let same = txn.edge_child(&b'a').expect("a node");
  assert!(node.ptr_eq(&same));
  drop(node);
  assert_eq!(same.strong_count(), 2);
  assert_eq!(txn.commit().len(), 2);
}

// ----- snapshot isolation across all mutators, layouts, and threads -------

#[derive(Clone, Debug)]
enum FullOp {
  Insert(Vec<u8>, u32),
  Remove(Vec<u8>),
  DeleteExact(Vec<u8>),
  Upsert(Vec<u8>, Option<u32>),
  RemoveDescendants(Vec<u8>),
  DeletePrefix(Vec<u8>),
  DrainDescendants(Vec<u8>),
  DrainPrefix(Vec<u8>),
  Clear,
  Snapshot,
  Forget(usize),
}

fn full_op_strategy() -> impl Strategy<Value = FullOp> {
  prop_oneof![
    4 => (key_strategy(), 0u32..1000).prop_map(|(k, v)| FullOp::Insert(k, v)),
    2 => key_strategy().prop_map(FullOp::Remove),
    1 => key_strategy().prop_map(FullOp::DeleteExact),
    2 => (key_strategy(), prop::option::of(0u32..1000)).prop_map(|(k, v)| FullOp::Upsert(k, v)),
    1 => key_strategy().prop_map(FullOp::RemoveDescendants),
    1 => key_strategy().prop_map(FullOp::DeletePrefix),
    1 => key_strategy().prop_map(FullOp::DrainDescendants),
    1 => key_strategy().prop_map(FullOp::DrainPrefix),
    1 => Just(FullOp::Clear),
    2 => Just(FullOp::Snapshot),
    1 => (0usize..3).prop_map(FullOp::Forget),
  ]
}

fn model_drain_sync(model: &mut BTreeMap<Vec<u8>, u32>, prefix: &[u8], with_key: bool) -> Vec<u32> {
  let goes = |k: &[u8]| k.starts_with(prefix) && (with_key || k.len() > prefix.len());
  let values = model
    .iter()
    .filter(|(k, _)| goes(k))
    .map(|(_, v)| *v)
    .collect();
  model.retain(|k, _| !goes(k));
  values
}

proptest! {
  #![proptest_config(proptest_cfg())]
  #[test]
  fn sync_model_with_snapshots_matches_reference(
    ops in prop::collection::vec(full_op_strategy(), 0..if cfg!(miri) { 14 } else { 60 }),
    via_txn in any::<bool>(),
  ) {
    let mut trie: Trie = Radix::new();
    let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    let mut snapshots: Vec<(Trie, BTreeMap<Vec<u8>, u32>)> = Vec::new();
    for op in ops {
      let mut txn = if via_txn { Some(trie.txn()) } else { None };
      let target: &mut Trie = match txn.as_mut() {
        Some(t) => t,
        None => &mut trie,
      };
      match op {
        FullOp::Snapshot => {
          snapshots.truncate(2);
          snapshots.push((target.clone(), model.clone()));
        }
        FullOp::Forget(i) => {
          if i < snapshots.len() {
            snapshots.remove(i);
          }
        }
        FullOp::Insert(k, v) => {
          prop_assert_eq!(target.insert(&k, v), model.insert(k, v));
        }
        FullOp::Remove(k) => {
          prop_assert_eq!(target.remove(k.as_slice()), model.remove(&k));
        }
        FullOp::DeleteExact(k) => {
          prop_assert_eq!(target.delete_exact(k.as_slice()), model.remove(&k).is_some());
        }
        FullOp::Upsert(k, v) => {
          let mut got = None;
          target.upsert_with(k.as_slice(), |old| {
            got = old;
            v
          });
          let want = match v {
            Some(v) => model.insert(k, v),
            None => model.remove(&k),
          };
          prop_assert_eq!(got, want);
        }
        FullOp::RemoveDescendants(k) => {
          let want = model_drain_sync(&mut model, &k, false).len();
          prop_assert_eq!(target.remove_descendants(k.as_slice()), want);
        }
        FullOp::DeletePrefix(k) => {
          let want = model_drain_sync(&mut model, &k, true).len();
          prop_assert_eq!(target.delete_prefix(k.as_slice()), want);
        }
        FullOp::DrainDescendants(k) => {
          let want = model_drain_sync(&mut model, &k, false);
          prop_assert_eq!(target.drain_descendants(k.as_slice()), want);
        }
        FullOp::DrainPrefix(k) => {
          let want = model_drain_sync(&mut model, &k, true);
          prop_assert_eq!(target.drain_prefix(k.as_slice()), want);
        }
        FullOp::Clear => {
          target.clear();
          model.clear();
        }
      }
      if let Some(t) = txn {
        trie = t.commit();
      }
      prop_assert_eq!(trie.len(), model.len());
      prop_assert_eq!(trie.count_values(), trie.len());
      prop_assert!(trie.is_canonical());
      prop_assert!(trie.iter().eq(model.iter().map(|(k, v)| (k.clone(), v))));
      for (snap, snap_model) in &snapshots {
        prop_assert_eq!(snap.len(), snap_model.len());
        prop_assert_eq!(snap.count_values(), snap.len());
        prop_assert!(snap.is_canonical());
        prop_assert!(snap.iter().eq(snap_model.iter().map(|(k, v)| (k.clone(), v))));
      }
    }
  }
}

#[test]
fn sync_snapshot_isolation_wide_table_long_labels_and_boxed_values() {
  use std::{boxed::Box, format, string::String};

  // Wide node (> 16 edges: crosses LIST -> 256-byte table) + long heap labels (> 16 bytes)
  // + boxed values, mutating across 16 <-> 17 boundary and clear_edges + reinsert.
  let mut trie: Radix<u8, Box<u64>> = Radix::new();
  let mut expected: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
  trie.insert(b"".as_slice(), Box::new(999));
  expected.insert(Vec::new(), 999);
  for i in 0u8..22 {
    let mut k = vec![i; 20];
    k.push(b'x');
    trie.insert(&k, Box::new(u64::from(i)));
    expected.insert(k, u64::from(i));
  }
  let mut long_child = vec![5u8; 20];
  long_child.extend_from_slice(b"extra-long-suffix-for-join");
  trie.insert(&long_child, Box::new(500));
  expected.insert(long_child.clone(), 500);

  let snap_wide = trie.clone();
  let mut txn = trie.txn();
  // Shrink across 22 -> 17 -> 16 -> 15 on a shared wide table.
  for i in 15u8..22 {
    let mut k = vec![i; 20];
    k.push(b'x');
    assert_eq!(txn.remove(&k), Some(Box::new(u64::from(i))));
  }
  // Remove intermediate node so long labels join under a shared parent.
  let mut k5 = vec![5u8; 20];
  k5.push(b'x');
  assert!(txn.delete_exact(&k5));
  txn.upsert_with(&long_child, |old| {
    assert_eq!(old, Some(Box::new(500)));
    Some(Box::new(501))
  });
  let snap_mid = txn.commit();

  // Clear all edges of a wide owned node (> 16 edges), then reinsert into the same node.
  let mut wide_own: Radix<u8, Box<u64>> = Radix::new();
  wide_own.insert(b"".as_slice(), Box::new(0));
  for i in 0u8..20 {
    wide_own.insert(&[i], Box::new(u64::from(i) + 1));
  }
  assert_eq!(wide_own.remove_descendants(b"".as_slice()), 20);
  assert_eq!(wide_own.len(), 1);
  assert!(wide_own.is_canonical());
  for i in (0u8..20).rev() {
    assert_eq!(wide_own.insert(&[i], Box::new(u64::from(i) + 100)), None);
  }
  assert_eq!(wide_own.len(), 21);
  assert!(wide_own.is_canonical());
  for i in 0u8..20 {
    assert_eq!(wide_own.get(&[i]), Some(&Box::new(u64::from(i) + 100)));
  }

  // Mixed-ownership Cut::Join and Cut::Fold: owned parent over shared child.
  let mut plain_base: Radix<u8, u64> = Radix::new();
  plain_base.insert(b"a".as_slice(), 1);
  plain_base.insert(b"ab".as_slice(), 2);
  plain_base.insert(b"z".as_slice(), 9);
  let mut plain_work = plain_base.clone();
  plain_work.insert(b"z".as_slice(), 10); // root is ours; "a" child is still shared
  assert_eq!(plain_work.remove(b"ab".as_slice()), Some(2)); // Cut::Fold on shared child
  assert_eq!(plain_work.get(b"a".as_slice()), Some(&1));
  assert_eq!(plain_work.get(b"ab".as_slice()), None);
  assert_eq!(plain_base.get(b"ab".as_slice()), Some(&2));
  assert!(plain_work.is_canonical() && plain_base.is_canonical());

  let mut join_base: Radix<u8, Box<u64>> = Radix::new();
  join_base.insert(b"px/1".as_slice(), Box::new(1));
  join_base.insert(b"px/2".as_slice(), Box::new(2));
  join_base.insert(b"z".as_slice(), Box::new(9));
  let mut join_work = join_base.clone();
  join_work.insert(b"z".as_slice(), Box::new(10)); // root is ours; "px/" child is shared
  assert_eq!(join_work.remove(b"px/1".as_slice()), Some(Box::new(1))); // Cut::Join on shared child
  assert_eq!(join_work.get(b"px/2".as_slice()), Some(&Box::new(2)));
  assert_eq!(join_base.get(b"px/1".as_slice()), Some(&Box::new(1)));
  assert!(join_work.is_canonical() && join_base.is_canonical());

  // UTF-8 wide table (> 16 edges) + multi-byte split + long labels (> 16 bytes).
  let mut text: Radix<Utf8, String> = Radix::new();
  let mut text_model: BTreeMap<String, String> = BTreeMap::new();
  for ch in 'a'..='u' {
    let k = format!("{ch}é/long-segment-over-sixteen-bytes");
    let v = format!("val-{ch}");
    text.insert(&k, v.clone());
    text_model.insert(k, v);
  }
  text.insert("aè/long-segment-over-sixteen-bytes", String::from("grave"));
  text_model.insert(
    String::from("aè/long-segment-over-sixteen-bytes"),
    String::from("grave"),
  );
  let text_snap = text.clone();
  assert_eq!(text.delete_prefix("a"), 2);
  assert_eq!(
    text.remove("bé/long-segment-over-sixteen-bytes"),
    Some(String::from("val-b"))
  );
  assert!(text.is_canonical());
  assert!(text_snap.is_canonical());
  assert!(
    text_snap
      .iter()
      .eq(text_model.iter().map(|(k, v)| (k.clone(), v)))
  );

  // Verify original wide snapshot stayed 100% untouched.
  assert!(snap_wide.is_canonical());
  assert!(snap_mid.is_canonical());
  assert!(
    snap_wide
      .iter()
      .map(|(k, v)| (k, **v))
      .eq(expected.into_iter())
  );
}

/// Thread 1 reads shared nodes (plain + boxed values, long heap labels, wide table) from
/// an old snapshot and then drops it while Thread 2 mutates a derived trie in place across
/// the `strong_count` 2 -> 1 transition (`ArcKind::get` `Acquire` ordering).
///
/// The `two_threads` name ensures Miri CI runs this under `-Zmiri-many-seeds=0..64`.
#[test]
fn two_threads_read_snapshot_while_writer_mutates_in_place() {
  use std::{
    boxed::Box,
    sync::{Arc, Barrier},
    thread,
  };

  let rounds = if cfg!(miri) { 1 } else { 32 };
  for round in 0..rounds {
    let mut base: Radix<u8, Box<u64>> = Radix::new();
    let long_a = b"a/abcdefghijklmnopqrstuvwxyz";
    let long_b = b"a/abcdefghijklmnopqrstuvwx_2";
    base.insert(b"a".as_slice(), Box::new(1));
    base.insert(long_a.as_slice(), Box::new(2));
    base.insert(long_b.as_slice(), Box::new(3));
    for i in 0u8..18 {
      base.insert(&[b'a', b'/', i], Box::new(10 + u64::from(i)));
    }
    base.insert(b"other".as_slice(), Box::new(99));

    let mut work = base.clone();
    // Copy root so root is owned by `work`, while the "a" subtree is shared (count == 2).
    work.insert(b"other".as_slice(), Box::new(100));

    let expected_a: Vec<(Vec<u8>, u64)> = base
      .walk_prefix(b"a".as_slice())
      .map(|(k, v)| (k, **v))
      .collect();
    let barrier = Arc::new(Barrier::new(2));

    let final_work = thread::scope(|scope| {
      let b1 = Arc::clone(&barrier);
      let reader = scope.spawn(move || {
        b1.wait();
        assert_eq!(base.get(b"a".as_slice()), Some(&Box::new(1)));
        assert_eq!(base.get(long_a.as_slice()), Some(&Box::new(2)));
        assert_eq!(base.get(long_b.as_slice()), Some(&Box::new(3)));
        assert_eq!(base.get(b"other".as_slice()), Some(&Box::new(99)));
        let got: Vec<(Vec<u8>, u64)> = base
          .walk_prefix(b"a".as_slice())
          .map(|(k, v)| (k, **v))
          .collect();
        assert_eq!(got, expected_a);
        drop(base);
      });

      let b2 = Arc::clone(&barrier);
      let writer = scope.spawn(move || {
        b2.wait();
        match round % 4 {
          0 => {
            assert_eq!(
              work.insert(long_a.as_slice(), Box::new(20)),
              Some(Box::new(2))
            );
            assert_eq!(work.remove(long_b.as_slice()), Some(Box::new(3)));
          }
          1 => {
            work.upsert_with(b"a".as_slice(), |old| old.map(|v| Box::new(*v + 10)));
            assert!(work.delete_exact(&[b'a', b'/', 17]));
            assert!(work.delete_exact(&[b'a', b'/', 16]));
          }
          2 => {
            assert_eq!(work.remove_descendants(b"a".as_slice()), 20);
          }
          _ => {
            assert_eq!(work.delete_prefix(b"a".as_slice()), 21);
          }
        }
        work
      });

      reader.join().unwrap();
      writer.join().unwrap()
    });

    assert!(final_work.is_canonical());
    assert_eq!(final_work.count_values(), final_work.len());
  }
}
