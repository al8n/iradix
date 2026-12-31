//! Cursors over every small trie, between all bounds, in every order of the two ends.

use super::{
  teardown::{deep, on_a_small_stack},
  walk,
};
use crate::node::{Cursor, RcKind, Root, SliceWalk};
use core::ops::Bound::{self, Excluded, Included, Unbounded};
use std::{alloc::Global, boxed::Box, vec, vec::Vec};

type Trie<V> = Root<RcKind, u8, V, Global>;
type Keyed<'a, V> = Cursor<'a, RcKind, u8, V, Global, Global, true>;
type Plain<'a, V> = Cursor<'a, RcKind, u8, V, Global, Global, false>;

/// What a cursor must give, in the order of the keys.
type Entries<V> = Vec<(Vec<u8>, V)>;

/// All keys over two letters that are no longer than this, in their order.
fn keys(longest: usize) -> Vec<Vec<u8>> {
  let mut keys = vec![vec![]];
  let mut from = 0;
  for _ in 0..longest {
    let to = keys.len();
    for i in from..to {
      for letter in [1, 2] {
        let key = [keys[i].as_slice(), &[letter]].concat();
        keys.push(key);
      }
    }
    from = to;
  }
  keys.sort();
  keys
}

/// Takes the cursor through orders of `next` and `next_back`, all of them for the last
/// three entries, and folds what is left at every step.
fn check_every_order<V: PartialEq + core::fmt::Debug>(
  keyed: &Keyed<'_, V>,
  plain: &Plain<'_, V>,
  left: &[(Vec<u8>, V)],
) {
  assert!(keyed.left() >= left.len() && plain.left() >= left.len());
  let mut found = Vec::new();
  keyed
    .clone()
    .fold((), |(), key, value| found.push((key.to_vec(), value)));
  assert!(
    found
      .iter()
      .map(|(key, value)| (key, *value))
      .eq(left.iter().map(|(k, v)| (k, v)))
  );
  found.clear();
  keyed
    .clone()
    .rfold((), |(), key, value| found.push((key.to_vec(), value)));
  let reversed = left.iter().rev().map(|(key, value)| (key, value));
  assert!(found.iter().map(|(key, value)| (key, *value)).eq(reversed));

  let mut found = Vec::new();
  plain.clone().fold((), |(), key, value| {
    assert!(key.is_empty());
    found.push(value);
  });
  assert!(
    found
      .iter()
      .copied()
      .eq(left.iter().map(|(_, value)| value))
  );
  found.clear();
  plain.clone().rfold((), |(), _, value| found.push(value));
  assert!(
    found
      .iter()
      .copied()
      .eq(left.iter().rev().map(|(_, value)| value))
  );

  for from_back in [false, true] {
    let (mut keyed, mut plain) = (keyed.clone(), plain.clone());
    let rest = if from_back {
      let (value, key) = (keyed.next_back().unwrap(), keyed.back_key());
      assert_eq!(plain.next_back().unwrap(), value);
      let last = left.split_last();
      let expected = last.map(|((key, value), _)| (key.as_slice(), value));
      assert_eq!(value.map(|value| (key, value)), expected);
      last.map(|(_, rest)| rest)
    } else {
      let (value, key) = (keyed.next().unwrap(), keyed.front_key());
      assert_eq!(plain.next().unwrap(), value);
      let first = left.split_first();
      let expected = first.map(|((key, value), _)| (key.as_slice(), value));
      assert_eq!(value.map(|value| (key, value)), expected);
      first.map(|(_, rest)| rest)
    };
    match rest {
      Some(rest) if rest.len() < 3 || from_back == rest.len().is_multiple_of(2) => {
        check_every_order(&keyed, &plain, rest);
      }
      Some(_) => {}
      // One end that has come is the end for both.
      None => {
        assert_eq!(keyed.left(), 0);
        assert_eq!(
          (keyed.next().unwrap(), keyed.next_back().unwrap()),
          (None, None)
        );
      }
    }
  }
}

fn start<'a, V, const KEYS: bool>(
  start: impl FnOnce(&mut Cursor<'a, RcKind, u8, V, Global, Global, KEYS>),
) -> Cursor<'a, RcKind, u8, V, Global, Global, KEYS> {
  let mut cursor = Cursor::new_in(Global);
  start(&mut cursor);
  cursor
}

fn walks<'k>(bound: Bound<&'k Vec<u8>>) -> Bound<SliceWalk<'k, u8>> {
  bound.map(|key| walk(key))
}

/// `share` is how many of the pairs of bounds are left out for one that is taken, other
/// ones for each trie.
fn check_all<V: Clone + PartialEq + core::fmt::Debug>(share: usize, value: impl Fn(u32) -> V) {
  let (stored, asked) = (keys(2), keys(3));
  // Under Miri only some of the 128 tries.
  let (step, share) = if cfg!(miri) { (37, 97) } else { (1, share) };
  for set in (0..1usize << stored.len()).step_by(step) {
    let mut trie = Trie::new_in(Global);
    let mut entries = Entries::new();
    for (i, key) in stored.iter().enumerate() {
      if set >> i & 1 == 1 {
        let value = value(i as u32);
        trie.insert(walk(key), value.clone()).unwrap();
        entries.push((key.clone(), value));
      }
    }
    let within = |goes: &dyn Fn(&[u8]) -> bool| -> Entries<V> {
      entries
        .iter()
        .filter(|(key, _)| goes(key))
        .cloned()
        .collect()
    };

    let (keyed, plain) = (start(|c| c.start(&trie)), start(|c| c.start(&trie)));
    assert_eq!((keyed.left(), plain.left()), (entries.len(), entries.len()));
    check_every_order(&keyed, &plain, &entries);

    for prefix in &asked {
      for with_key in [true, false] {
        let expected =
          within(&|key| key.starts_with(prefix) && (with_key || key.len() > prefix.len()));
        let keyed = start(|c| c.start_prefix(&trie, walk(prefix), with_key).unwrap());
        let plain = start(|c| c.start_prefix(&trie, walk(prefix), with_key).unwrap());
        check_every_order(&keyed, &plain, &expected);
      }
    }

    let mut bounds = vec![Unbounded];
    bounds.extend(asked.iter().flat_map(|key| [Included(key), Excluded(key)]));
    for (i, lower) in bounds.iter().enumerate() {
      for upper in bounds.iter().skip((set + i) % share).step_by(share) {
        let expected = within(&|key| {
          let is_behind = match lower {
            Included(lower) => key >= lower.as_slice(),
            Excluded(lower) => key > lower.as_slice(),
            Unbounded => true,
          };
          is_behind
            && match upper {
              Included(upper) => key <= upper.as_slice(),
              Excluded(upper) => key < upper.as_slice(),
              Unbounded => true,
            }
        });
        let keyed = start(|c| c.start_range(&trie, walks(*lower), walks(*upper)).unwrap());
        let plain = start(|c| c.start_range(&trie, walks(*lower), walks(*upper)).unwrap());
        check_every_order(&keyed, &plain, &expected);
      }
    }
  }
}

/// Values in the edges, and all of them the same: only their places tell them apart.
#[test]
fn both_ends_meet_among_equal_numbers() {
  check_all(5, |_| 7u8);
}

#[test]
fn both_ends_meet_among_values_with_a_node() {
  check_all(5, Box::new);
}

/// A value without a size has a place all the same.
#[test]
fn both_ends_meet_among_values_without_a_size() {
  check_all(30, |_| ());
  #[derive(Clone, PartialEq, Debug)]
  struct Nothing;
  check_all(30, |_| Nothing);
}

#[test]
fn a_trie_that_was_emptied_has_nothing_to_give() {
  let mut trie = Trie::<u32>::new_in(Global);
  for key in [b"".as_slice(), b"a", b"ab"] {
    trie.insert(walk(key), 1).unwrap();
  }
  assert_eq!(trie.delete_prefix(walk(b"")).unwrap(), 3);
  let mut cursor = Keyed::new_in(Global);
  cursor.start(&trie);
  assert_eq!(
    (cursor.next().unwrap(), cursor.next_back().unwrap()),
    (None, None)
  );

  trie.insert(walk(b""), 2).unwrap();
  let mut cursor = Keyed::new_in(Global);
  cursor.start(&trie);
  assert_eq!(cursor.next_back().unwrap(), Some(&2));
  assert_eq!(
    (cursor.next().unwrap(), cursor.next_back().unwrap()),
    (None, None)
  );
}

/// Down the whole chain and up again. A key is put together from the one before, so this
/// takes no longer for a deep trie.
#[test]
fn a_cursor_does_not_need_stack_for_the_depth() {
  on_a_small_stack(|| {
    let depth = if cfg!(miri) { 60 } else { 100_000 };
    let trie = deep::<RcKind>(depth, true);
    let start = || {
      let mut cursor = Cursor::<_, _, _, _, _, true>::new_in(Global);
      cursor.start(&trie);
      cursor
    };
    // The nodes from the top, then the leaves beside them from the bottom.
    let order = || {
      (0..=depth)
        .map(|n| (n, n))
        .chain((0..depth).rev().map(|n| (n + 1, n)))
    };

    let mut expected = order();
    start().fold((), |(), key, value| {
      assert_eq!(expected.next(), Some((key.len(), *value)));
    });
    assert_eq!(expected.next(), None);
    let mut expected = order();
    start().rfold((), |(), key, value| {
      assert_eq!(expected.next_back(), Some((key.len(), *value)));
    });
    assert_eq!(expected.next(), None);

    let (mut cursor, mut expected) = (start(), order());
    loop {
      let value = cursor.next().unwrap().copied();
      assert_eq!(
        value.map(|value| (cursor.front_key().len(), value)),
        expected.next()
      );
      let value = cursor.next_back().unwrap().copied();
      assert_eq!(
        value.map(|value| (cursor.back_key().len(), value)),
        expected.next_back()
      );
      if value.is_none() {
        break;
      }
    }

    // Between two keys at the lower end.
    let mut key = vec![0; depth];
    let from = key.clone();
    key[depth - 3] = 1;
    let mut cursor = Cursor::<_, _, _, _, _, true>::new_in(Global);
    let (lower, upper) = (
      Excluded(walk(&from[..depth - 1])),
      Included(walk(&key[..depth - 2])),
    );
    cursor.start_range(&trie, lower, upper).unwrap();
    let mut found = vec![];
    cursor.fold((), |(), key, value| found.push((key.len(), *value)));
    assert_eq!(
      found,
      [
        (depth, depth),
        (depth, depth - 1),
        (depth - 1, depth - 2),
        (depth - 2, depth - 3)
      ]
    );
  });
}
