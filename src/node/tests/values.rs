//! Values of every layout: plain ones, which lie in the edges, and all others.

use crate::unsync::Radix;
use core::{cell::Cell, fmt::Debug};
use std::string::String;

/// Puts values in, replaces them under a snapshot, and takes them out of both.
fn check<V: Clone + PartialEq + Debug>(value: impl Fn(u8) -> V) {
  // In their order, and with nodes that have a value and edges, or only one of them.
  let keys: [&[u8]; 6] = [b"", b"a", b"ab", b"abcd", b"abce", b"b"];
  let mut trie = Radix::<u8, V>::new();
  for (key, i) in keys.iter().zip(0..) {
    assert_eq!(trie.insert(*key, value(i)), None);
  }
  let mut snapshot = trie.clone();
  for (key, i) in keys.iter().zip(0..) {
    assert_eq!(trie.get(*key), Some(&value(i)));
    assert_eq!(trie.insert(*key, value(i + 10)), Some(value(i)));
    trie.upsert_with(*key, |old| {
      assert_eq!(old, Some(value(i + 10)));
      Some(value(i + 20))
    });
  }
  for (key, i) in keys.iter().zip(0..) {
    assert_eq!(snapshot.get(*key), Some(&value(i)));
    assert_eq!(trie.remove(*key), Some(value(i + 20)));
  }
  assert!(trie.is_empty());
  let values = snapshot.drain_prefix(b"".as_slice());
  assert_eq!(values, [0, 1, 2, 3, 4, 5].map(value));
  assert!(snapshot.is_empty());
}

#[test]
fn a_value_can_have_any_layout() {
  #[derive(Clone, PartialEq, Debug)]
  #[repr(align(64))]
  struct Aligned(u8);

  check(|_| ());
  check(|i| i > 2);
  check(char::from);
  check(i16::from);
  check(f64::from);
  check(u64::from);
  // As large as a plain one, but not on the list.
  check(|i| [i; 8]);
  check(|i| Some(u32::from(i)));
  check(u128::from);
  check(|i| [u64::from(i); 25]);
  check(Aligned);
  check(|i| String::from(char::from(i)));
}

thread_local! {
  static LIVE: Cell<usize> = const { Cell::new(0) };
}

/// Has no size, but is counted.
#[derive(PartialEq, Debug)]
struct Unit;

impl Unit {
  fn new() -> Self {
    LIVE.set(LIVE.get() + 1);
    Self
  }
}

impl Clone for Unit {
  fn clone(&self) -> Self {
    Self::new()
  }
}

impl Drop for Unit {
  fn drop(&mut self) {
    LIVE.set(LIVE.get() - 1);
  }
}

#[test]
fn a_value_without_a_size_is_dropped_once() {
  check(|_| Unit::new());
  assert_eq!(LIVE.get(), 0);
}
