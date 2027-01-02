//! Differential model fuzzer for `iradix` against `BTreeMap`.
//!
//! Exercises `unsync::Radix`, `sync::Radix` + `sync::Txn`, large out-of-front values
//! (`[u64; 5]`), and UTF-8 tries (`Radix<Utf8, u64>`) across every mutator, point lookup,
//! ancestor/prefix/range/scan query, and version diff while retaining historical snapshots
//! and comparing every kept snapshot against its paired `BTreeMap` at the end.
#![no_main]

use std::{
  collections::{BTreeMap, BTreeSet},
  fmt::Debug,
  ops::Bound,
};

use arbitrary::{Arbitrary, Result, Unstructured};
use iradix::{Scratch, Utf8, sync, unsync};
use libfuzzer_sys::fuzz_target;

const MAX_SNAPSHOTS: usize = 16;

/// Byte key biased toward a small alphabet for deep shared prefixes, with occasional
/// arbitrary bytes to grow wide (> 16-edge) nodes and labels past 16 bytes.
#[derive(Clone, Debug)]
struct ByteKey(Vec<u8>);

impl<'a> Arbitrary<'a> for ByteKey {
  fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
    let len = u.int_in_range(0..=24)?;
    let mut key = Vec::with_capacity(len);
    for _ in 0..len {
      let pick = u.arbitrary::<u8>()?;
      key.push(if pick < 220 {
        b'a' + (pick % 3)
      } else {
        u.arbitrary()?
      });
    }
    Ok(Self(key))
  }
}

/// Valid UTF-8 key mixing ASCII and 2/3/4-byte scalar values so splits and range bounds
/// land around multi-byte UTF-8 boundaries.
#[derive(Clone, Debug)]
struct Utf8Key(String);

impl<'a> Arbitrary<'a> for Utf8Key {
  fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
    const ALPHABET: &[char] = &['a', 'b', '/', 'é', 'α', '中', '€', '🦀', '🚀'];
    let len = u.int_in_range(0..=16)?;
    let mut s = String::with_capacity(len * 2);
    for _ in 0..len {
      let idx = usize::from(u.arbitrary::<u8>()?) % ALPHABET.len();
      s.push(ALPHABET[idx]);
    }
    Ok(Self(s))
  }
}

#[derive(Clone, Copy, Debug, Arbitrary)]
enum BoundTag {
  Unbounded,
  Included,
  Excluded,
}

#[derive(Clone, Debug, Arbitrary)]
enum Mutation<K> {
  Insert(K, u64),
  Remove(K),
  DeleteExact(K),
  Upsert(K, Option<u64>),
  RemoveDescendants(K),
  DeletePrefix(K),
  DrainDescendants(K),
  DrainPrefix(K),
  Clear,
}

#[derive(Clone, Debug, Arbitrary)]
enum Op<K> {
  Mut(Mutation<K>),
  KeepSnapshot(u8),
  ForkFromSnapshot(u8),
  TxnBatch {
    ops: Vec<Mutation<K>>,
    commit: bool,
  },
  QueryPoint(K),
  QueryRange {
    lo_tag: BoundTag,
    lo: K,
    hi_tag: BoundTag,
    hi: K,
  },
  QueryPrefix(K),
  QueryPath(K),
}

#[derive(Debug, Arbitrary)]
enum Input {
  UnsyncBytes(Vec<Op<ByteKey>>),
  SyncBytesTxn(Vec<Op<ByteKey>>),
  UnsyncLargeVal(Vec<Op<ByteKey>>),
  SyncUtf8(Vec<Op<Utf8Key>>),
}

trait KeyOps: Clone + Ord + Debug {
  type View: Ord + ?Sized + Debug;

  fn as_view(&self) -> &Self::View;
  fn view_len(view: &Self::View) -> usize;
  fn view_starts_with(haystack: &Self::View, prefix: &Self::View) -> bool;
}

impl KeyOps for Vec<u8> {
  type View = [u8];

  fn as_view(&self) -> &[u8] {
    self.as_slice()
  }

  fn view_len(view: &[u8]) -> usize {
    view.len()
  }

  fn view_starts_with(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.starts_with(prefix)
  }
}

impl KeyOps for String {
  type View = str;

  fn as_view(&self) -> &str {
    self.as_str()
  }

  fn view_len(view: &str) -> usize {
    view.len()
  }

  fn view_starts_with(haystack: &str, prefix: &str) -> bool {
    haystack.starts_with(prefix)
  }
}

fn map_mutation<W, K>(m: Mutation<W>, unwrap: fn(W) -> K) -> Mutation<K> {
  match m {
    Mutation::Insert(k, v) => Mutation::Insert(unwrap(k), v),
    Mutation::Remove(k) => Mutation::Remove(unwrap(k)),
    Mutation::DeleteExact(k) => Mutation::DeleteExact(unwrap(k)),
    Mutation::Upsert(k, v) => Mutation::Upsert(unwrap(k), v),
    Mutation::RemoveDescendants(k) => Mutation::RemoveDescendants(unwrap(k)),
    Mutation::DeletePrefix(k) => Mutation::DeletePrefix(unwrap(k)),
    Mutation::DrainDescendants(k) => Mutation::DrainDescendants(unwrap(k)),
    Mutation::DrainPrefix(k) => Mutation::DrainPrefix(unwrap(k)),
    Mutation::Clear => Mutation::Clear,
  }
}

fn mutation_key<K>(m: &Mutation<K>) -> Option<&K> {
  match m {
    Mutation::Insert(k, _)
    | Mutation::Remove(k)
    | Mutation::DeleteExact(k)
    | Mutation::Upsert(k, _)
    | Mutation::RemoveDescendants(k)
    | Mutation::DeletePrefix(k)
    | Mutation::DrainDescendants(k)
    | Mutation::DrainPrefix(k) => Some(k),
    Mutation::Clear => None,
  }
}

fn make_bound<K: KeyOps>(tag: BoundTag, key: &K) -> Bound<&K::View> {
  match tag {
    BoundTag::Unbounded => Bound::Unbounded,
    BoundTag::Included => Bound::Included(key.as_view()),
    BoundTag::Excluded => Bound::Excluded(key.as_view()),
  }
}

fn model_drain<K: KeyOps, V: Clone>(
  model: &mut BTreeMap<K, V>,
  prefix: &K::View,
  inclusive: bool,
) -> Vec<V> {
  let p_len = K::view_len(prefix);
  let matches = |k: &K| {
    let kv = k.as_view();
    K::view_starts_with(kv, prefix) && (inclusive || K::view_len(kv) > p_len)
  };
  let values = model
    .iter()
    .filter(|(k, _)| matches(k))
    .map(|(_, v)| v.clone())
    .collect();
  model.retain(|k, _| !matches(k));
  values
}

fn model_in_range<K: KeyOps>(k: &K, lo: Bound<&K::View>, hi: Bound<&K::View>) -> bool {
  let kv = k.as_view();
  let ok_lo = match lo {
    Bound::Unbounded => true,
    Bound::Included(b) => kv >= b,
    Bound::Excluded(b) => kv > b,
  };
  let ok_hi = match hi {
    Bound::Unbounded => true,
    Bound::Included(b) => kv <= b,
    Bound::Excluded(b) => kv < b,
  };
  ok_lo && ok_hi
}

fn model_range<'a, K: KeyOps, V>(
  model: &'a BTreeMap<K, V>,
  lo: Bound<&K::View>,
  hi: Bound<&K::View>,
) -> Vec<(K, &'a V)> {
  model
    .iter()
    .filter(|(k, _)| model_in_range(k, lo, hi))
    .map(|(k, v)| (k.clone(), v))
    .collect()
}

fn model_prefix<'a, K: KeyOps, V>(
  model: &'a BTreeMap<K, V>,
  prefix: &K::View,
  inclusive: bool,
) -> Vec<(K, &'a V)> {
  let p_len = K::view_len(prefix);
  model
    .iter()
    .filter(|(k, _)| {
      let kv = k.as_view();
      K::view_starts_with(kv, prefix) && (inclusive || K::view_len(kv) > p_len)
    })
    .map(|(k, v)| (k.clone(), v))
    .collect()
}

fn model_ancestors<'a, K: KeyOps, V>(
  model: &'a BTreeMap<K, V>,
  key: &K::View,
  inclusive: bool,
) -> Vec<(K, &'a V)> {
  let k_len = K::view_len(key);
  model
    .iter()
    .filter(|(k, _)| {
      let kv = k.as_view();
      let len = K::view_len(kv);
      k_len >= len && (inclusive || len < k_len) && K::view_starts_with(key, kv)
    })
    .map(|(k, v)| (k.clone(), v))
    .collect()
}

macro_rules! run_txn_batch {
  (sync, $trie:ident, $model:ident, $batch:ident, $commit:ident, $unwrap:ident, $apply:ident) => {{
    let base_trie = $trie.clone();
    let base_model = $model.clone();
    let mut txn = $trie.txn();
    let mut staged_model = $model.clone();
    for raw_m in $batch {
      let m = map_mutation(raw_m, $unwrap);
      $apply(&mut txn, &mut staged_model, m);
    }
    if $commit {
      $trie = txn.commit();
      $model = staged_model;
    } else {
      drop(txn);
      assert!($trie.ptr_eq(&base_trie));
      assert_eq!($model, base_model);
    }
  }};
  (unsync, $trie:ident, $model:ident, $batch:ident, $commit:ident, $unwrap:ident, $apply:ident) => {{
    let base_trie = $trie.clone();
    let base_model = $model.clone();
    let mut working = $trie.clone();
    let mut staged_model = $model.clone();
    for raw_m in $batch {
      let m = map_mutation(raw_m, $unwrap);
      $apply(&mut working, &mut staged_model, m);
    }
    if $commit {
      $trie = working;
      $model = staged_model;
    } else {
      drop(working);
      assert!($trie.ptr_eq(&base_trie));
      assert_eq!($model, base_model);
    }
  }};
}

macro_rules! define_runner {
  ($fn_name:ident, $mod_path:ident, $key_ty:ty, $view_ty:ty, $comp_ty:ty, $val_ty:ty, $make_val:expr) => {
    fn $fn_name<W>(ops: Vec<Op<W>>, unwrap_key: fn(W) -> $key_ty) {
      type Trie = $mod_path::Radix<$comp_ty, $val_ty>;
      type Model = BTreeMap<$key_ty, $val_ty>;

      fn apply_mutation(trie: &mut Trie, model: &mut Model, m: Mutation<$key_ty>) {
        match m {
          Mutation::Insert(key, raw) => {
            let val: $val_ty = ($make_val)(raw);
            assert_eq!(
              trie.insert(key.as_view(), val.clone()),
              model.insert(key, val)
            );
          }
          Mutation::Remove(key) => {
            assert_eq!(trie.remove(key.as_view()), model.remove(&key));
          }
          Mutation::DeleteExact(key) => {
            assert_eq!(
              trie.delete_exact(key.as_view()),
              model.remove(&key).is_some()
            );
          }
          Mutation::Upsert(key, raw) => {
            let next_val: Option<$val_ty> = raw.map($make_val);
            let mut seen = None;
            trie.upsert_with(key.as_view(), |old| {
              seen = old;
              next_val.clone()
            });
            let expected_old = match next_val {
              Some(v) => model.insert(key, v),
              None => model.remove(&key),
            };
            assert_eq!(seen, expected_old);
          }
          Mutation::RemoveDescendants(prefix) => {
            let expected = model_drain(model, prefix.as_view(), false).len();
            assert_eq!(trie.remove_descendants(prefix.as_view()), expected);
          }
          Mutation::DeletePrefix(prefix) => {
            let expected = model_drain(model, prefix.as_view(), true).len();
            assert_eq!(trie.delete_prefix(prefix.as_view()), expected);
          }
          Mutation::DrainDescendants(prefix) => {
            let expected = model_drain(model, prefix.as_view(), false);
            assert_eq!(trie.drain_descendants(prefix.as_view()), expected);
          }
          Mutation::DrainPrefix(prefix) => {
            let expected = model_drain(model, prefix.as_view(), true);
            assert_eq!(trie.drain_prefix(prefix.as_view()), expected);
          }
          Mutation::Clear => {
            trie.clear();
            model.clear();
          }
        }
        assert_eq!(trie.len(), model.len());
        assert_eq!(trie.is_empty(), model.is_empty());
      }

      fn check_full_snapshot(trie: &Trie, model: &Model, scratch: &mut Scratch<$comp_ty>) {
        assert_eq!(trie.len(), model.len());
        assert_eq!(trie.is_empty(), model.is_empty());

        let exp_entries: Vec<($key_ty, &$val_ty)> =
          model.iter().map(|(k, v)| (k.clone(), v)).collect();
        let exp_rev: Vec<($key_ty, &$val_ty)> = exp_entries.iter().rev().cloned().collect();
        let exp_keys: Vec<$key_ty> = model.keys().cloned().collect();
        let exp_vals: Vec<&$val_ty> = model.values().collect();

        assert_eq!(trie.minimum(), exp_entries.first().cloned());
        assert_eq!(trie.maximum(), exp_entries.last().cloned());
        assert_eq!(trie.first_value(), exp_vals.first().copied());
        assert_eq!(trie.last_value(), exp_vals.last().copied());

        assert!(trie.iter().eq(exp_entries.iter().cloned()));
        assert!(trie.iter().rev().eq(exp_rev.iter().cloned()));
        assert!(trie.keys().eq(exp_keys.iter().cloned()));
        assert!(trie.values().eq(exp_vals.iter().copied()));

        // Interleaved double-ended `iter()` check.
        let mut it = trie.iter();
        let mut front = Vec::new();
        let mut back = Vec::new();
        let mut take_front = true;
        while let Some(item) = if take_front {
          it.next()
        } else {
          it.next_back()
        } {
          if take_front {
            front.push(item);
          } else {
            back.push(item);
          }
          take_front = !take_front;
        }
        assert!(it.next().is_none());
        assert!(it.next_back().is_none());
        back.reverse();
        front.extend(back);
        assert_eq!(front, exp_entries);

        // Full `scan(..)` check reusing `scratch`.
        let mut scan = trie
          .scan::<$view_ty, _, _>(.., scratch)
          .expect("global scratch scan");
        let mut scanned = Vec::new();
        while let Some((k, v)) = scan.try_next().expect("scan try_next") {
          scanned.push((k.to_owned(), v));
        }
        assert_eq!(scanned, exp_entries);
      }

      fn check_versions(a: &Trie, ma: &Model, b: &Trie, mb: &Model, mark_keys: &[$key_ty]) {
        if a.ptr_eq(b) {
          assert_eq!(ma, mb);
        }

        let mut marks: $mod_path::Radix<$comp_ty, usize> = $mod_path::Radix::new();
        let mut unique_marks: Vec<($key_ty, usize)> = Vec::new();
        for key in mark_keys {
          if marks.get(key.as_view()).is_none() {
            let id = unique_marks.len();
            marks.insert(key.as_view(), id);
            unique_marks.push((key.clone(), id));
          }
        }

        let mut reported = BTreeSet::new();
        a.for_each_changed(b, &marks, |&id| {
          assert!(
            reported.insert(id),
            "for_each_changed reported duplicate mark"
          );
        });

        let mut expected_from_shares = BTreeSet::new();
        for (prefix, id) in &unique_marks {
          let shared = a.shares_prefix(b, prefix.as_view());
          let pa = model_prefix(ma, prefix.as_view(), true);
          let pb = model_prefix(mb, prefix.as_view(), true);
          if shared {
            assert_eq!(pa, pb, "shares_prefix=true with different entries");
          } else {
            expected_from_shares.insert(*id);
          }
          if pa != pb {
            assert!(
              reported.contains(id),
              "for_each_changed missed changed prefix"
            );
          }
        }
        assert_eq!(reported, expected_from_shares);
      }

      let mut trie = Trie::new();
      let mut model = Model::new();
      let mut snapshots: Vec<(Trie, Model)> = Vec::new();
      let mut seen_keys: Vec<$key_ty> = Vec::new();
      let mut scratch: Scratch<$comp_ty> = Scratch::new();

      let mut remember_key = |k: &$key_ty| {
        if seen_keys.len() < 32 {
          seen_keys.push(k.clone());
        }
      };

      for op in ops {
        match op {
          Op::Mut(raw_m) => {
            let m = map_mutation(raw_m, unwrap_key);
            if let Some(k) = mutation_key(&m) {
              remember_key(k);
            }
            apply_mutation(&mut trie, &mut model, m);
          }
          Op::KeepSnapshot(slot) => {
            let entry = (trie.clone(), model.clone());
            if snapshots.len() < MAX_SNAPSHOTS {
              snapshots.push(entry);
            } else {
              snapshots[usize::from(slot) % MAX_SNAPSHOTS] = entry;
            }
          }
          Op::ForkFromSnapshot(slot) => {
            if !snapshots.is_empty() {
              let idx = usize::from(slot) % snapshots.len();
              trie = snapshots[idx].0.clone();
              model = snapshots[idx].1.clone();
            }
          }
          Op::TxnBatch { ops: batch, commit } => {
            run_txn_batch!(
              $mod_path,
              trie,
              model,
              batch,
              commit,
              unwrap_key,
              apply_mutation
            );
          }
          Op::QueryPoint(raw_k) => {
            let k = unwrap_key(raw_k);
            let kv = k.as_view();
            assert_eq!(trie.get(kv), model.get(&k));
            assert_eq!(trie.contains(kv), model.contains_key(&k));
            let anc_inc = model_ancestors(&model, kv, true);
            let anc_strict = model_ancestors(&model, kv, false);
            assert_eq!(trie.get_ancestor(kv), anc_inc.last().map(|(_, v)| *v));
            assert_eq!(trie.strict_ancestor(kv), anc_strict.last().map(|(_, v)| *v));
            assert_eq!(trie.has_ancestor(kv), !anc_inc.is_empty());
          }
          Op::QueryRange {
            lo_tag,
            lo,
            hi_tag,
            hi,
          } => {
            let lo_k = unwrap_key(lo);
            let hi_k = unwrap_key(hi);
            let lo_b = make_bound(lo_tag, &lo_k);
            let hi_b = make_bound(hi_tag, &hi_k);
            let exp = model_range(&model, lo_b, hi_b);
            let exp_rev: Vec<($key_ty, &$val_ty)> = exp.iter().rev().cloned().collect();
            let exp_vals: Vec<&$val_ty> = exp.iter().map(|(_, v)| *v).collect();
            let exp_vals_rev: Vec<&$val_ty> = exp_vals.iter().rev().copied().collect();

            assert!(
              trie
                .range::<$view_ty, _>((lo_b, hi_b))
                .eq(exp.iter().cloned())
            );
            assert!(
              trie
                .range::<$view_ty, _>((lo_b, hi_b))
                .rev()
                .eq(exp_rev.iter().cloned())
            );
            assert!(
              trie
                .values_range::<$view_ty, _>((lo_b, hi_b))
                .eq(exp_vals.iter().copied())
            );
            assert!(
              trie
                .values_range::<$view_ty, _>((lo_b, hi_b))
                .rev()
                .eq(exp_vals_rev.iter().copied())
            );

            // Reused `Scratch` scan interleaved front/back.
            let mut scan = trie
              .scan::<$view_ty, _, _>((lo_b, hi_b), &mut scratch)
              .expect("scan");
            let mut front = Vec::new();
            let mut back = Vec::new();
            let mut take_front = true;
            loop {
              let item = if take_front {
                scan.try_next().expect("try_next")
              } else {
                scan.try_next_back().expect("try_next_back")
              };
              let Some((k, v)) = item else {
                break;
              };
              if take_front {
                front.push((k.to_owned(), v));
              } else {
                back.push((k.to_owned(), v));
              }
              take_front = !take_front;
            }
            back.reverse();
            front.extend(back);
            assert_eq!(front, exp);
          }
          Op::QueryPrefix(raw_p) => {
            let p = unwrap_key(raw_p);
            remember_key(&p);
            let pv = p.as_view();
            let exp_inc = model_prefix(&model, pv, true);
            let exp_strict = model_prefix(&model, pv, false);
            assert!(trie.walk_prefix(pv).eq(exp_inc.iter().cloned()));
            assert!(trie.walk_prefix(pv).rev().eq(exp_inc.iter().rev().cloned()));
            assert!(trie.walk_prefix_strict(pv).eq(exp_strict.iter().cloned()));
            assert!(
              trie
                .walk_prefix_strict(pv)
                .rev()
                .eq(exp_strict.iter().rev().cloned())
            );
            assert!(
              trie
                .descendants_inclusive(pv)
                .eq(exp_inc.iter().map(|(_, v)| *v))
            );
            assert!(trie.descendants(pv).eq(exp_strict.iter().map(|(_, v)| *v)));

            let mut scan = trie.scan_prefix(pv, &mut scratch).expect("scan_prefix");
            let mut scanned = Vec::new();
            while let Some((k, v)) = scan.try_next().expect("scan_prefix next") {
              scanned.push((k.to_owned(), v));
            }
            assert_eq!(scanned, exp_inc);
          }
          Op::QueryPath(raw_k) => {
            let k = unwrap_key(raw_k);
            let kv = k.as_view();
            let exp = model_ancestors(&model, kv, true);
            assert!(trie.walk_path(kv).eq(exp.iter().cloned()));
            assert!(trie.ancestors(kv).eq(exp.iter().map(|(_, v)| *v)));
          }
        }
      }

      // Compare the final tree and EVERY kept snapshot against its paired `BTreeMap`.
      check_full_snapshot(&trie, &model, &mut scratch);
      for (snap, snap_model) in &snapshots {
        check_full_snapshot(snap, snap_model, &mut scratch);
        check_versions(&trie, &model, snap, snap_model, &seen_keys);
      }
      for pair in snapshots.windows(2) {
        check_versions(&pair[1].0, &pair[1].1, &pair[0].0, &pair[0].1, &seen_keys);
      }
    }
  };
}

fn expand_large(v: u64) -> [u64; 5] {
  [v, v ^ 1, v ^ 2, v ^ 3, v ^ 4]
}

define_runner!(run_unsync_bytes, unsync, Vec<u8>, [u8], u8, u64, |v: u64| v);
define_runner!(run_sync_bytes_txn, sync, Vec<u8>, [u8], u8, u64, |v: u64| v);
define_runner!(
  run_unsync_large,
  unsync,
  Vec<u8>,
  [u8],
  u8,
  [u64; 5],
  expand_large
);
define_runner!(run_sync_utf8, sync, String, str, Utf8, u64, |v: u64| v);

fuzz_target!(|input: Input| match input {
  Input::UnsyncBytes(ops) => run_unsync_bytes(ops, |k| k.0),
  Input::SyncBytesTxn(ops) => run_sync_bytes_txn(ops, |k| k.0),
  Input::UnsyncLargeVal(ops) => run_unsync_large(ops, |k| k.0),
  Input::SyncUtf8(ops) => run_sync_utf8(ops, |k| k.0),
});
