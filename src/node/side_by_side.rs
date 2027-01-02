//! The same edits on the real trie and on its model, with everything compared: what
//! they give back, all nodes, labels and values, and how many links there are to each
//! node.
//!
//! The unit tests and the fuzzer read the edits from a list of bytes.

use core::{array, fmt::Debug};
use std::{alloc::Global, boxed::Box, format, string::String, vec, vec::Vec};

use super::{
  Cursor, RcKind, Root, SliceWalk,
  model::{self, IterWalk},
};
use crate::Utf8;

/// What a key is made of.
trait Component: crate::Component + Debug {
  /// The component that stands for this byte.
  fn of(byte: u8) -> Self;
}

impl Component for u8 {
  fn of(byte: u8) -> Self {
    byte
  }
}

impl Component for Utf8 {
  fn of(byte: u8) -> Self {
    Self::new(byte)
  }
}

impl Component for u32 {
  fn of(byte: u8) -> Self {
    u32::from(byte) << 7
  }
}

impl Component for String {
  fn of(byte: u8) -> Self {
    format!("{byte:03}")
  }
}

/// What a key leads to.
trait Value: Clone + PartialEq + Debug {
  /// The value that stands for this number.
  fn of(number: u64) -> Self;
}

impl Value for u64 {
  fn of(number: u64) -> Self {
    number
  }
}

impl Value for u32 {
  fn of(number: u64) -> Self {
    number as u32
  }
}

impl Value for Box<u64> {
  fn of(number: u64) -> Self {
    Box::new(number)
  }
}

/// A list of bytes to choose from. It ends with zeros.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
  fn byte(&mut self) -> u8 {
    let Some((first, rest)) = self.0.split_first() else {
      return 0;
    };
    self.0 = rest;
    *first
  }

  /// Few letters, so that keys have much in common, and now and then any, so that nodes
  /// get wide, or so many that a label needs a buffer.
  fn key<C: Component>(&mut self) -> Vec<C> {
    let mut key = Vec::new();
    for _ in 0..self.byte() % 6 {
      match self.byte() {
        letter @ 0..160 => key.push(C::of(letter % 3)),
        160..224 => key.push(C::of(self.byte())),
        run => key.extend((0..run % 32).map(|_| C::of(run % 2))),
      }
    }
    key
  }
}

/// One version of the trie, twice.
struct Twins<C, V> {
  real: Root<RcKind, C, V, Global>,
  model: model::Root<RcKind, C, V, Global>,
}

impl<C, V> Clone for Twins<C, V> {
  fn clone(&self) -> Self {
    Self {
      real: self.real.clone(),
      model: self.model.clone(),
    }
  }
}

/// Makes the same call on both, compares the results, and gives one back. The key comes
/// in one piece to the real trie, and component by component to the model.
macro_rules! both {
  ($twins:ident.$call:ident($key:expr $(, $argument:expr)?)) => {{
    let real = $twins.real.$call(SliceWalk::new($key) $(, $argument)?).unwrap();
    let model = $twins.model.$call(IterWalk::new($key) $(, $argument)?).unwrap();
    assert_eq!(real, model);
    real
  }};
}

impl<C: Component, V: Value> Twins<C, V> {
  fn new() -> Self {
    Self {
      real: Root::new_in(Global),
      model: model::Root::new_in(Global),
    }
  }

  fn edit(&mut self, op: u8, key: &[C], number: u64) {
    let value = || V::of(number);
    match op {
      0..20 => drop(both!(self.insert(key, value()))),
      20..30 => drop(both!(self.remove(key))),
      30..34 => {
        both!(self.delete_exact(key));
      }
      34..42 => {
        let mut seen = [None, None];
        let [real, model] = &mut seen;
        // Every second one takes the value out.
        let keeps = op.is_multiple_of(2);
        let real = |old| {
          *real = old;
          keeps.then(value)
        };
        let model = |old| {
          *model = old;
          keeps.then(value)
        };
        let walks = (SliceWalk::new(key), IterWalk::new(key));
        if op < 38 {
          self.real.upsert_with(walks.0, real).unwrap();
          self.model.upsert_with(walks.1, model).unwrap();
        } else {
          self.real.try_upsert_with(walks.0, real).unwrap();
          self.model.try_upsert_with(walks.1, model).unwrap();
        }
        assert_eq!(seen[0], seen[1]);
      }
      42..46 => {
        both!(self.remove_descendants(key));
      }
      46..48 => {
        both!(self.delete_prefix(key));
      }
      48..50 => drop(both!(self.drain_descendants(key))),
      50..52 => drop(both!(self.drain_prefix(key))),
      52 => {
        self.real.clear();
        self.model.clear();
      }
      _ => {}
    }
    let [real, model] = [
      self.real.get(SliceWalk::new(key)),
      self.model.get(IterWalk::new(key)),
    ];
    assert_eq!(real, model);
  }

  fn assert_same(&self) {
    assert_eq!(self.real.len(), self.model.len());
    assert_eq!(self.real.count_values(), self.real.len());
    assert!(self.real.is_canonical());
    let mut links = match (self.real.link(), self.model.link()) {
      (None, None) => return,
      (Some(real), Some(model)) => vec![(real, model)],
      _ => panic!("only one of them is empty"),
    };
    while let Some((real, model)) = links.pop() {
      assert_eq!(real.strong_count(), model.strong_count());
      let (real, model) = (real.node(), model.node());
      assert_eq!(real.value(), model.value());
      assert_eq!(real.len(), model.len());
      for (real, model) in real.edges().iter().zip(model.edges()) {
        assert_eq!(real.label(), model.label());
        assert_eq!(real.target().value(), model.target().value());
        match (real.child(), model.child()) {
          (None, None) => {}
          (Some(real), Some(model)) => links.push((real, model)),
          _ => panic!("only one of them leads to a node"),
        }
      }
    }
  }

  /// All entries by the cursors, from the front and from the back in turns.
  fn assert_same_entries(&self) {
    let mut real = Cursor::<_, _, _, _, _, true>::new_in(Global);
    let mut model = model::Cursor::<_, _, _, _, _, true>::new_in(Global);
    real.start(&self.real);
    model.start(&self.model);
    loop {
      let values = (real.next().unwrap(), model.next().unwrap());
      assert_eq!(values.0, values.1);
      assert_eq!(real.front_key(), model.front_key());
      let values = (real.next_back().unwrap(), model.next_back().unwrap());
      assert_eq!(values.0, values.1);
      assert_eq!(real.back_key(), model.back_key());
      if values.0.is_none() {
        return;
      }
    }
  }
}

/// Reads edits on up to four versions from `data`, and makes them.
fn run_with<C: Component, V: Value>(data: &[u8]) {
  let mut input = Input(data);
  let mut versions: [Twins<C, V>; 4] = array::from_fn(|_| Twins::new());
  let mut number = 0;
  while !input.0.is_empty() {
    let op = input.byte();
    let (at, op) = (usize::from(op >> 6), op % 64);
    if op >= 56 {
      versions[at] = versions[usize::from(op) % 4].clone();
      continue;
    }
    number += 1;
    let key = input.key::<C>();
    versions[at].edit(op, &key, number);
    versions[at].assert_same();
  }
  for twins in &versions {
    twins.assert_same();
    twins.assert_same_entries();
  }
}

/// Reads edits from `data` and makes them. The first byte chooses the kind of the
/// components and of the values.
pub fn run(data: &[u8]) {
  let Some((kind, data)) = data.split_first() else {
    return;
  };
  match kind % 5 {
    0 => run_with::<u8, u64>(data),
    1 => run_with::<u8, Box<u64>>(data),
    2 => run_with::<u32, u64>(data),
    3 => run_with::<String, Box<u64>>(data),
    _ => run_with::<Utf8, u32>(data),
  }
}

#[cfg(test)]
mod tests;
