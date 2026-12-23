//! What happens when the last link to a node goes.

use super::BigAlloc;
use crate::node::{ArcKind, Edge, Label, Link, Node, RcKind, Root, ptr::Counter};
use core::{
  alloc::Allocator,
  cell::{Cell, RefCell},
};
use std::{
  alloc::Global,
  panic::{AssertUnwindSafe, catch_unwind},
  sync::{Arc, Barrier},
  thread, vec,
  vec::Vec,
};

/// Knows every [`Noted`] that was made, and lets one of their drops unwind.
#[derive(Default)]
struct Log {
  /// How often each one was dropped.
  drops: RefCell<Vec<usize>>,
  dropped: Cell<usize>,
  unwind_at: Cell<Option<usize>>,
}

impl Log {
  fn note(&self) -> Noted<'_> {
    let mut drops = self.drops.borrow_mut();
    drops.push(0);
    Noted {
      log: self,
      id: drops.len() - 1,
    }
  }

  fn assert_each_dropped_once(&self) {
    assert!(self.drops.borrow().iter().all(|drops| *drops == 1));
  }
}

/// A component or a value whose drops are counted.
struct Noted<'a> {
  log: &'a Log,
  id: usize,
}

impl Clone for Noted<'_> {
  fn clone(&self) -> Self {
    self.log.note()
  }
}

impl Drop for Noted<'_> {
  fn drop(&mut self) {
    self.log.drops.borrow_mut()[self.id] += 1;
    self.log.dropped.set(self.log.dropped.get() + 1);
    assert_ne!(
      self.log.unwind_at.get(),
      Some(self.log.dropped.get()),
      "drop"
    );
  }
}

type NotedLink<'a, P> = Link<P, Noted<'a>, Noted<'a>, BigAlloc>;

/// Builds a node with these edges, and with an index if there are enough of them.
fn node<P, C, V, A>(
  value: Option<V>,
  edges: impl IntoIterator<Item = (Label<C, A>, Link<P, C, V, A>)>,
  alloc: &A,
) -> Link<P, C, V, A>
where
  P: Counter,
  C: Clone,
  A: Allocator + Clone,
{
  let mut node = Node::<P, C, V, A>::with_children(value, Vec::new_in(alloc.clone()));
  for (i, (label, child)) in edges.into_iter().enumerate() {
    let update = node.firsts_with_inserted(i, label[0].clone());
    node.insert_child_edge(i, Edge { label, child }, update);
  }
  Link::new_in(node, alloc.clone())
}

fn noted_label<'a>(log: &'a Log, len: usize, alloc: &BigAlloc) -> Label<Noted<'a>, BigAlloc> {
  Label::from_iter_in((0..len).map(|_| log.note()), alloc.clone())
}

/// Every kind of place that a destructor can stand in: a wide node with an index,
/// inner nodes with and without a value, leaves, short labels and long ones.
fn sample<'a, P: Counter>(log: &'a Log, alloc: &BigAlloc) -> NotedLink<'a, P> {
  let leaf = || node(Some(log.note()), [], alloc);
  let pair = |value| {
    let edges = [
      (noted_label(log, 1, alloc), leaf()),
      (noted_label(log, 20, alloc), leaf()),
    ];
    node(value, edges, alloc)
  };
  let mut edges = vec![
    (noted_label(log, 2, alloc), pair(None)),
    (noted_label(log, 17, alloc), pair(Some(log.note()))),
  ];
  edges.extend((0..8).map(|_| (noted_label(log, 1, alloc), leaf())));
  let wide = node(Some(log.note()), edges, alloc);
  node(None, [(noted_label(log, 3, alloc), wide)], alloc)
}

fn check_every_unwind<P: Counter>() {
  // Destructors of values and components: the first one unwinds, then the second ...
  for at in 1.. {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let trie = sample::<P>(&log, &alloc);
    log.dropped.set(0);
    log.unwind_at.set(Some(at));
    let unwound = catch_unwind(AssertUnwindSafe(|| drop(trie))).is_err();
    log.assert_each_dropped_once();
    alloc.assert_empty();
    if !unwound {
      assert_eq!(at, log.dropped.get() + 1);
      break;
    }
  }
  // Deallocations of blocks, child lists, indexes and long labels.
  for at in 1.. {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let trie = sample::<P>(&log, &alloc);
    alloc.stats.deallocations.set(0);
    alloc.stats.fail_deallocation_at.set(Some(at));
    let unwound = catch_unwind(AssertUnwindSafe(|| drop(trie))).is_err();
    log.assert_each_dropped_once();
    alloc.assert_empty();
    if !unwound {
      assert_eq!(at, alloc.stats.deallocations.get() + 1);
      break;
    }
  }
}

#[test]
fn an_unwinding_destructor_stops_no_other() {
  check_every_unwind::<ArcKind>();
  check_every_unwind::<RcKind>();
}

#[test]
fn shared_nodes_go_with_their_last_owner() {
  fn check<P: Counter>() {
    for first_goes_first in [true, false] {
      let (log, alloc) = (Log::default(), BigAlloc::default());
      let shared = sample::<P>(&log, &alloc);
      let before = log.drops.borrow().clone();
      let owner = |shared| {
        let edge = (noted_label(&log, 1, &alloc), shared);
        node(Some(log.note()), [edge], &alloc)
      };
      let (first, second) = (owner(shared.clone()), owner(shared.clone()));
      assert_eq!(shared.strong_count(), 3);
      drop(shared);
      let (goes, stays) = if first_goes_first {
        (first, second)
      } else {
        (second, first)
      };
      drop(goes);
      assert!(log.drops.borrow().starts_with(&before));
      assert_eq!(stays.count(), 15);
      drop(stays);
      log.assert_each_dropped_once();
      alloc.assert_empty();
    }
  }
  check::<ArcKind>();
  check::<RcKind>();
}

/// A value that owns another version of the trie that it lies in.
struct Holder<P: Counter>(Option<Root<P, u8, Holder<P>, BigAlloc>>);

impl<P: Counter> Clone for Holder<P> {
  fn clone(&self) -> Self {
    Self(self.0.clone())
  }
}

#[test]
fn a_value_can_hold_a_snapshot_of_its_own_trie() {
  fn check<P: Counter>() {
    let alloc = BigAlloc::default();
    let mut trie = Root::<P, u8, Holder<P>, _>::new_in(alloc.clone());
    for key in [b"a".as_slice(), b"ab", b"abc", b"abd", b"b"] {
      let snapshot = trie.clone();
      trie.insert::<[u8], _>(key.iter(), Holder(Some(snapshot)));
    }
    let last = trie.clone();
    drop(trie);
    assert_eq!(last.count_values(), 5);
    drop(last);
    alloc.assert_empty();
  }
  check::<ArcKind>();
  check::<RcKind>();
}

#[test]
fn a_removal_leaves_the_node_right_when_a_destructor_unwinds() {
  type Tree<'a, P> = Root<P, u8, Noted<'a>, BigAlloc>;
  fn check<P: Counter>(left: usize, edit: impl Fn(&mut Tree<'_, P>)) {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = Tree::<P>::new_in(alloc.clone());
    // Wide enough for an index, before and after the removal of one.
    for key in 0..12u8 {
      trie.insert::<[u8], _>([key].iter(), log.note());
    }
    log.unwind_at.set(Some(log.dropped.get() + 1));
    assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut trie))).is_err());
    assert_eq!(trie.len(), left);
    assert_eq!(trie.count_values(), left);
    assert!(trie.is_canonical());
    drop(trie);
    log.assert_each_dropped_once();
    alloc.assert_empty();
  }
  fn check_both<P: Counter>() {
    check::<P>(11, |trie| {
      trie.delete_prefix::<[u8], _, _>(|| b"\x03".iter());
    });
    check::<P>(0, |trie| {
      trie.remove_descendants::<[u8], _, _>(|| b"".iter());
    });
  }
  check_both::<ArcKind>();
  check_both::<RcKind>();
}

#[test]
fn teardown_allocates_nothing() {
  fn check<P: Counter>() {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = sample::<P>(&log, &alloc);
    // More levels than the count can keep without an allocation.
    for _ in 0..40 {
      let leaf = node(Some(log.note()), [], &alloc);
      let edges = [
        (noted_label(&log, 1, &alloc), trie),
        (noted_label(&log, 1, &alloc), leaf),
      ];
      trie = node(None, edges, &alloc);
    }
    alloc.stats.sealed.set(true);
    drop(trie);
    log.assert_each_dropped_once();
    alloc.assert_empty();
  }
  check::<ArcKind>();
  check::<RcKind>();
}

/// A trie of `depth` nodes below each other, built from the last one up, because
/// a mutator takes the whole way down for each key. Each node has a value, and with
/// `bushy` also a leaf that comes after the way down.
fn deep<P: Counter>(depth: usize, bushy: bool) -> Root<P, u8, usize, Global> {
  let label = |c| Label::from_iter_in([c], Global);
  let leaf = |value| node(Some(value), [], &Global);
  let mut top = leaf(depth);
  for value in (0..depth).rev() {
    let mut edges = vec![(label(0), top)];
    if bushy {
      edges.push((label(1), leaf(value)));
    }
    top = node(Some(value), edges, &Global);
  }
  Root {
    root: Some(top),
    len: if bushy { 2 * depth + 1 } else { depth + 1 },
    alloc: Global,
  }
}

#[test]
fn depth_does_not_need_stack() {
  fn check<P: Counter>() {
    let depth = if cfg!(miri) { 200 } else { 100_000 };
    for bushy in [false, true] {
      let trie = deep::<P>(depth, bushy);
      assert_eq!(trie.count_values(), trie.len());
      assert!(trie.is_canonical());
      let key = vec![0u8; depth];
      assert_eq!(trie.get::<[u8], _>(key.iter()), Some(&depth));

      let mut snapshot = trie.clone();
      drop(trie);
      assert_eq!(snapshot.count_values(), snapshot.len());
      snapshot.clear();
      assert!(snapshot.is_empty());
    }
    drop(deep::<P>(depth, true));
  }
  thread::Builder::new()
    .stack_size(256 * 1024)
    .spawn(|| {
      check::<ArcKind>();
      check::<RcKind>();
    })
    .unwrap()
    .join()
    .unwrap();
}

/// Two owners in two threads, which have some nodes in common and some not. Miri
/// runs this in many orders.
#[test]
fn two_threads_let_go_at_the_same_time() {
  let rounds = if cfg!(miri) { 1 } else { 500 };
  for _ in 0..rounds {
    let value = Arc::new(());
    let mut txn = crate::sync::Radix::new().txn();
    for key in [b"a".as_slice(), b"ab", b"ac", b"b", b"bcd"] {
      txn.insert(key, value.clone());
    }
    let one = txn.commit();
    let mut txn = one.txn();
    txn.insert(b"abc".as_slice(), value.clone());
    let other = txn.commit();

    let barrier = Barrier::new(2);
    thread::scope(|scope| {
      let barrier = &barrier;
      scope.spawn(move || {
        barrier.wait();
        drop(one);
      });
      scope.spawn(move || {
        barrier.wait();
        drop(other);
      });
    });
    assert_eq!(Arc::strong_count(&value), 1);
  }
}
