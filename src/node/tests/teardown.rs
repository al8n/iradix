//! What happens when the last link to a node goes.

use super::{BigAlloc, walk};
use crate::{
  SharedAllocator,
  node::{
    ArcKind, Link, RcKind, Root,
    block::{Label, Loose},
    count::Counter,
  },
};
use core::cell::{Cell, RefCell};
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

type NotedLink<'a, P, C> = Link<P, C, Noted<'a>, BigAlloc>;

/// Builds a node with these edges.
fn node<P, C, V, A>(
  value: Option<V>,
  edges: impl IntoIterator<Item = (Label<C, A>, Link<P, C, V, A>)>,
  alloc: &A,
) -> Link<P, C, V, A>
where
  P: Counter,
  C: Clone,
  A: SharedAllocator,
{
  let mut node = Link::with_room(0, alloc).unwrap();
  node.replace_value(value);
  for (i, (label, child)) in edges.into_iter().enumerate() {
    node.insert_edge(i, Loose::to(label, child, alloc)).unwrap();
  }
  node
}

fn label_of<C>(len: usize, component: impl Fn() -> C, alloc: &BigAlloc) -> Label<C, BigAlloc> {
  Label::collect((0..len).map(|_| component()), alloc.clone()).unwrap()
}

/// Every kind of place that a destructor can stand in: a wide node, inner nodes with
/// and without a value, leaves, short labels and long ones.
fn sample<'a, P: Counter, C: Clone>(
  log: &'a Log,
  component: impl Fn() -> C,
  alloc: &BigAlloc,
) -> NotedLink<'a, P, C> {
  let label = |len| label_of(len, &component, alloc);
  let leaf = || node(Some(log.note()), [], alloc);
  let pair = |value| node(value, [(label(1), leaf()), (label(20), leaf())], alloc);
  let mut edges = vec![(label(2), pair(None)), (label(17), pair(Some(log.note())))];
  edges.extend((0..8).map(|_| (label(1), leaf())));
  let wide = node(Some(log.note()), edges, alloc);
  node(None, [(label(3), wide)], alloc)
}

fn check_every_unwind<P: Counter>() {
  // Destructors of values and components: the first one unwinds, then the second ...
  for at in 1.. {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let trie = sample::<P, _>(&log, || log.note(), &alloc);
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
  // Deallocations of blocks and of long labels.
  for at in 1.. {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let trie = sample::<P, _>(&log, || 7u8, &alloc);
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
      let shared = sample::<P, _>(&log, || log.note(), &alloc);
      let before = log.drops.borrow().clone();
      let owner = |shared| {
        let edge = (label_of(1, || log.note(), &alloc), shared);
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
      assert_eq!(stays.node().count(), 15);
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
      trie.insert(walk(key), Holder(Some(snapshot))).unwrap();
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
  fn check<P: Counter>(width: u8, gone: usize, edit: impl Fn(&mut Tree<'_, P>)) {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = Tree::<P>::new_in(alloc.clone());
    for key in 0..width {
      trie.insert(walk(&[key]), log.note()).unwrap();
    }
    trie.insert(walk(&[5, 0]), log.note()).unwrap();
    trie.insert(walk(&[5, 1]), log.note()).unwrap();
    trie.insert(walk(&[5, 1, 0]), log.note()).unwrap();
    log.unwind_at.set(Some(log.dropped.get() + 1));
    let left = trie.len() - gone;
    assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut trie))).is_err());
    assert_eq!(trie.len(), left);
    assert_eq!(trie.count_values(), left);
    assert!(trie.is_canonical());
    drop(trie);
    log.assert_each_dropped_once();
    alloc.assert_empty();
  }
  fn check_all<P: Counter>(width: u8) {
    check::<P>(width, 1, |trie| {
      trie.delete_prefix(walk(b"\x03")).unwrap();
    });
    check::<P>(width, 1, |trie| {
      trie.delete_exact(walk(b"\x05\x01")).unwrap();
    });
    check::<P>(width, 2, |trie| {
      trie.delete_prefix(walk(b"\x05\x01")).unwrap();
    });
    check::<P>(width, 3, |trie| {
      trie.remove_descendants(walk(b"\x05")).unwrap();
    });
    check::<P>(width, usize::from(width) + 3, |trie| {
      trie.remove_descendants(walk(b"")).unwrap();
    });
  }
  // A node with a list of bytes, and one with a table.
  for width in [12, 20] {
    check_all::<ArcKind>(width);
    check_all::<RcKind>(width);
  }
}

#[test]
fn teardown_allocates_nothing() {
  fn check<P: Counter>() {
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = sample::<P, _>(&log, || log.note(), &alloc);
    // More levels than the count can keep without an allocation.
    for _ in 0..40 {
      let leaf = node(Some(log.note()), [], &alloc);
      let edges = [
        (label_of(1, || log.note(), &alloc), trie),
        (label_of(1, || log.note(), &alloc), leaf),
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
pub(super) fn deep<P: Counter>(depth: usize, bushy: bool) -> Root<P, u8, usize, Global> {
  let label = |c| Label::copy_of(&[c], Global).unwrap();
  let leaf = |c, value| Loose::leaf(label(c), value, &Global).unwrap();
  let mut way_down = leaf(0, depth);
  for value in (0..depth).rev() {
    let mut node = Link::with_room(2, &Global).unwrap();
    node.replace_value(Some(value));
    node.insert_edge(0, way_down).unwrap();
    if bushy {
      node.insert_edge(1, leaf(1, value)).unwrap();
    }
    if value == 0 {
      return Root::over(node, Global);
    }
    way_down = Loose::to(label(0), node, &Global);
  }
  panic!("no depth");
}

pub(super) fn on_a_small_stack(run: fn()) {
  thread::Builder::new()
    .stack_size(256 * 1024)
    .spawn(run)
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn depth_does_not_need_stack() {
  fn check<P: Counter>() {
    let depth = if cfg!(miri) { 200 } else { 100_000 };
    for bushy in [false, true] {
      let trie = deep::<P>(depth, bushy);
      assert_eq!(trie.len(), if bushy { 2 * depth + 1 } else { depth + 1 });
      assert!(trie.is_canonical());
      let key = vec![0u8; depth];
      assert_eq!(trie.get(walk(&key)), Some(&depth));

      let mut snapshot = trie.clone();
      drop(trie);
      assert_eq!(snapshot.count_values(), snapshot.len());
      snapshot.clear();
      assert!(snapshot.is_empty());
    }
    drop(deep::<P>(depth, true));
  }
  on_a_small_stack(|| {
    check::<ArcKind>();
    check::<RcKind>();
  });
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

#[test]
fn cleared_drop_with_unwinding_component_labels_and_large_values_leaks_nothing() {
  use core::cmp::Ordering;

  #[derive(Clone)]
  struct OrdNoted<'a> {
    order: usize,
    _note: Noted<'a>,
  }

  impl PartialEq for OrdNoted<'_> {
    fn eq(&self, other: &Self) -> bool {
      self.order == other.order
    }
  }

  impl Eq for OrdNoted<'_> {}

  impl PartialOrd for OrdNoted<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
      Some(self.cmp(other))
    }
  }

  impl Ord for OrdNoted<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
      self.order.cmp(&other.order)
    }
  }

  #[derive(Clone)]
  struct LargeNoted<'a> {
    _pad: [u64; 5],
    _note: Noted<'a>,
  }

  fn check_component_clear<P: Counter>() {
    for at in 1..=8 {
      let (log, alloc) = (Log::default(), BigAlloc::default());
      let mut trie = Root::<P, OrdNoted<'_>, u32, BigAlloc>::new_in(alloc.clone());
      trie.insert(walk(&[]), 0).unwrap();
      for i in 0..6 {
        let key: Vec<_> = (0..4)
          .map(|_| OrdNoted {
            order: i,
            _note: log.note(),
          })
          .collect();
        trie.insert(walk(&key), i as u32 + 1).unwrap();
      }
      log.unwind_at.set(Some(log.dropped.get() + at));
      let unwound = catch_unwind(AssertUnwindSafe(|| {
        trie.remove_descendants(walk(&[])).unwrap();
      }))
      .is_err();
      assert!(unwound);
      assert_eq!(trie.len(), 1);
      assert_eq!(trie.count_values(), 1);
      assert!(trie.is_canonical());
      log.unwind_at.set(None);
      drop(trie);
      log.assert_each_dropped_once();
      alloc.assert_empty();
    }
  }

  fn check_large_value_unwind<P: Counter>() {
    // 1. Unwinding during `Rest::run()` teardown on a wide node with VALUE_IN_FRONT == false.
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = Root::<P, u8, LargeNoted<'_>, BigAlloc>::new_in(alloc.clone());
    trie
      .insert(
        walk(b""),
        LargeNoted {
          _pad: [0; 5],
          _note: log.note(),
        },
      )
      .unwrap();
    for i in 0u8..20 {
      trie
        .insert(
          walk(&[i]),
          LargeNoted {
            _pad: [u64::from(i); 5],
            _note: log.note(),
          },
        )
        .unwrap();
    }
    log.unwind_at.set(Some(log.dropped.get() + 5));
    assert!(catch_unwind(AssertUnwindSafe(|| drop(trie))).is_err());
    log.assert_each_dropped_once();
    alloc.assert_empty();

    // 2. Unwinding during `Cleared::drop()` (`remove_descendants`) on a wide node.
    let (log, alloc) = (Log::default(), BigAlloc::default());
    let mut trie = Root::<P, u8, LargeNoted<'_>, BigAlloc>::new_in(alloc.clone());
    trie
      .insert(
        walk(b""),
        LargeNoted {
          _pad: [0; 5],
          _note: log.note(),
        },
      )
      .unwrap();
    for i in 0u8..20 {
      trie
        .insert(
          walk(&[i]),
          LargeNoted {
            _pad: [u64::from(i); 5],
            _note: log.note(),
          },
        )
        .unwrap();
    }
    log.unwind_at.set(Some(log.dropped.get() + 3));
    assert!(
      catch_unwind(AssertUnwindSafe(|| {
        trie.remove_descendants(walk(b"")).unwrap();
      }))
      .is_err()
    );
    assert_eq!(trie.len(), 1);
    assert_eq!(trie.count_values(), 1);
    assert!(trie.is_canonical());
    log.unwind_at.set(None);
    drop(trie);
    log.assert_each_dropped_once();
    alloc.assert_empty();
  }

  check_component_clear::<RcKind>();
  check_component_clear::<ArcKind>();
  check_large_value_unwind::<RcKind>();
  check_large_value_unwind::<ArcKind>();
}
