//! A list of edits on up to four versions of a trie, against as many `BTreeMap`s.
#![no_main]

use arbitrary::{Arbitrary, Result, Unstructured};
use iradix::unsync::Radix;
use libfuzzer_sys::fuzz_target;
use std::collections::BTreeMap;

/// Few letters, so that keys share prefixes, and now and then any byte, so that nodes
/// get wide.
#[derive(Clone, Debug)]
struct Key(Vec<u8>);

impl<'a> Arbitrary<'a> for Key {
  fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
    let len = u.int_in_range(0..=24)?;
    let mut key = Vec::with_capacity(len);
    for _ in 0..len {
      let byte = u.arbitrary::<u8>()?;
      key.push(if byte < 224 {
        b'a' + byte % 3
      } else {
        u.arbitrary()?
      });
    }
    Ok(Self(key))
  }
}

#[derive(Arbitrary, Debug)]
enum Op {
  Insert(Key, u64),
  Remove(Key),
  DeleteExact(Key),
  /// Puts this in the place of what is there, or nothing.
  Upsert(Key, Option<u64>),
  RemoveDescendants(Key),
  DeletePrefix(Key),
  DrainDescendants(Key),
  DrainPrefix(Key),
  Clear,
  /// Puts a snapshot of the version at hand into this place.
  Snapshot(u8),
  /// Goes on with the version in this place.
  Switch(u8),
}

type Trie = Radix<u8, u64>;
type Model = BTreeMap<Vec<u8>, u64>;

/// The values that a bulk removal takes, in the order of the keys.
fn drain(model: &mut Model, key: &[u8], with_key: bool) -> Vec<u64> {
  let goes = |other: &[u8]| other.starts_with(key) && (with_key || other.len() > key.len());
  let values = model
    .iter()
    .filter(|(other, _)| goes(other))
    .map(|(_, value)| *value)
    .collect();
  model.retain(|other, _| !goes(other));
  values
}

fn check(trie: &Trie, model: &Model) {
  assert_eq!(trie.len(), model.len());
  let entries = model.iter().map(|(key, value)| (key.clone(), value));
  assert!(trie.iter().eq(entries));
}

fuzz_target!(|ops: Vec<Op>| {
  let mut versions: [(Trie, Model); 4] = Default::default();
  let mut at = 0;
  for op in ops {
    let (trie, model) = &mut versions[at];
    match op {
      Op::Insert(key, value) => {
        assert_eq!(trie.insert(&key.0, value), model.insert(key.0, value));
      }
      Op::Remove(key) => assert_eq!(trie.remove(&key.0), model.remove(&key.0)),
      Op::DeleteExact(key) => {
        assert_eq!(trie.delete_exact(&key.0), model.remove(&key.0).is_some());
      }
      Op::Upsert(key, value) => {
        let mut seen = None;
        trie.upsert_with(&key.0, |old| {
          seen = old;
          value
        });
        let old = match value {
          Some(value) => model.insert(key.0, value),
          None => model.remove(&key.0),
        };
        assert_eq!(seen, old);
      }
      Op::RemoveDescendants(key) => {
        let count = drain(model, &key.0, false).len();
        assert_eq!(trie.remove_descendants(&key.0), count);
      }
      Op::DeletePrefix(key) => {
        let count = drain(model, &key.0, true).len();
        assert_eq!(trie.delete_prefix(&key.0), count);
      }
      Op::DrainDescendants(key) => {
        assert_eq!(trie.drain_descendants(&key.0), drain(model, &key.0, false));
      }
      Op::DrainPrefix(key) => {
        assert_eq!(trie.drain_prefix(&key.0), drain(model, &key.0, true));
      }
      Op::Clear => {
        trie.clear();
        model.clear();
      }
      Op::Snapshot(place) => {
        let snapshot = (trie.clone(), model.clone());
        versions[usize::from(place) % 4] = snapshot;
      }
      Op::Switch(place) => at = usize::from(place) % 4,
    }
    let (trie, model) = &versions[at];
    assert_eq!(trie.len(), model.len());
  }
  for (trie, model) in &versions {
    check(trie, model);
  }
});
