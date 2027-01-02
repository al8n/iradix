use super::*;
use crate::node::{
  RcKind,
  tests::{BigAlloc, StatefulAlloc, Tracked},
};
use core::{cell::Cell, fmt::Debug};
#[cfg(target_pointer_width = "64")]
use std::{alloc::Global, ffi::OsString, string::String, sync::Arc};
use std::{
  boxed::Box,
  format,
  panic::{AssertUnwindSafe, catch_unwind},
  vec,
  vec::Vec,
};

#[cfg(target_pointer_width = "64")]
const _: () = {
  type Of<C> = Edge<ArcKind, C, u64, Global>;
  assert!(size_of::<Of<u8>>() == 32);
  assert!(size_of::<Of<char>>() == 32);
  assert!(size_of::<Of<u64>>() == 32);
  assert!(size_of::<Of<Arc<str>>>() == 32);
  assert!(size_of::<Of<String>>() == 40);
  // It is larger on Windows.
  assert!(size_of::<Of<OsString>>() == size_of::<OsString>() + 16);
  // A link is a pointer, whatever the allocator is.
  assert!(size_of::<Link<ArcKind, u8, u64, BigAlloc>>() == 8);
  assert!(size_of::<Option<Link<RcKind, u8, u64, BigAlloc>>>() == 8);
};

// Loom's counts are larger.
#[cfg(all(target_pointer_width = "64", not(loom)))]
#[test]
fn a_block_has_no_room_to_spare() {
  // SAFETY: These are few edges.
  let size = |room| unsafe { Shape::<ArcKind, u8, u64, Global>::layout(room) }.size();
  assert_eq!([0, 2, 10, 39, 256].map(size), [24, 104, 360, 1528, 8472]);
  // SAFETY: These are few edges.
  let size = |room| unsafe { Shape::<ArcKind, u32, (), Global>::layout(room) }.size();
  assert_eq!([0, 1, 2, 3].map(size), [16, 56, 88, 128]);
  // SAFETY: These are few edges.
  let size = |room| unsafe { Shape::<ArcKind, String, u8, Global>::layout(room) }.size();
  assert_eq!([0, 1, 2].map(size), [24, 64, 104]);
  // Behind the edges.
  // SAFETY: These are few edges.
  let size = |room| unsafe { Shape::<ArcKind, u8, [u64; 4], Global>::layout(room) }.size();
  assert_eq!([0, 2, 39].map(size), [48, 128, 1552]);
}

type Local<C, V> = Link<RcKind, C, V, BigAlloc>;

fn check_owners<P: Counter>() {
  let alloc = BigAlloc::default();
  let mut a = Link::<P, u8, _, _>::leaf(11u64, &alloc).unwrap();
  assert_eq!(a.strong_count(), 1);
  assert!(a.is_ours());
  let before = alloc.clones();
  assert_eq!(a.replace_value(Some(13)), Some(11));
  assert_eq!(alloc.clones(), before);

  let b = a.clone();
  assert_eq!(a.strong_count(), 2);
  assert!(a.ptr_eq(&b));
  assert!(!a.is_ours());
  // A shared node is never changed.
  assert!(catch_unwind(AssertUnwindSafe(|| a.replace_value(None))).is_err());
  assert!(catch_unwind(AssertUnwindSafe(|| drop(a.clear_edges()))).is_err());
  assert_eq!(a.node().value(), Some(&13));

  let c = a.copy(Some(14), Change::None, &alloc).unwrap();
  assert_eq!((b.node().value(), c.node().value()), (Some(&13), Some(&14)));
  assert!(!a.ptr_eq(&c));
  assert_eq!((a.strong_count(), c.strong_count()), (2, 1));
  assert_eq!(alloc.live(), 2);
  drop((a, b, c));
  alloc.assert_empty();

  let drops = Cell::new(0);
  let value = Tracked::new(0, &drops, Some(0));
  let owner = Link::<P, u8, _, _>::leaf(value, &alloc).unwrap();
  drop(owner.clone());
  assert_eq!(drops.get(), 0);
  assert!(catch_unwind(AssertUnwindSafe(|| drop(owner))).is_err());
  assert_eq!(drops.get(), 1);
  alloc.assert_empty();
}

#[test]
fn the_last_owner_frees_a_node() {
  check_owners::<ArcKind>();
  check_owners::<RcKind>();
}

#[test]
fn a_large_allocator_and_an_unwinding_value_leak_nothing() {
  type LargeAlloc = StatefulAlloc<512>;
  const { assert!(size_of::<LargeAlloc>() >= 4096) };
  let alloc = LargeAlloc::default();
  let drops = Cell::new(0);
  let components = (0..20).map(|id| Tracked::new(id, &drops, Some(0)));
  let label = Label::collect(components, alloc.clone()).unwrap();
  let owner = Link::<RcKind, u8, _, _>::leaf(label, &alloc).unwrap();
  assert_eq!(alloc.live(), 2);
  assert!(catch_unwind(AssertUnwindSafe(|| drop(owner))).is_err());
  assert_eq!(drops.get(), 20);
  alloc.assert_empty();
}

/// The numbers of edges at which something changes.
const BORDERS: [usize; 13] = [0, 1, 2, 4, 5, 8, 9, 16, 17, 32, 33, 128, 256];

/// A plain value, or one with a node of its own.
trait Value: PartialEq + Debug {
  fn of(i: usize) -> Self;
}

impl Value for u16 {
  fn of(i: usize) -> Self {
    i as u16
  }
}

impl Value for Box<usize> {
  fn of(i: usize) -> Self {
    Box::new(i)
  }
}

/// Nodes whose edges begin with these components. The label of edge `i` has
/// `i % 20 + 1` of them, and the value behind it is that of `i`.
struct Edges<'a, C, V> {
  components: &'a [C],
  alloc: BigAlloc,
  value: PhantomData<V>,
}

impl<C: Ord + Clone + Debug, V: Value> Edges<'_, C, V> {
  fn label(&self, i: usize) -> Vec<C> {
    vec![self.components[i].clone(); i % 20 + 1]
  }

  fn edge(&self, i: usize) -> Loose<'_, RcKind, C, V, BigAlloc> {
    let label = Label::copy_of(&self.label(i), self.alloc.clone()).unwrap();
    Loose::leaf(label, V::of(i), &self.alloc).unwrap()
  }

  /// `there` has the numbers of the edges, in the order of their components.
  fn check(&self, node: &Local<C, V>, there: &[usize]) {
    let node = node.node();
    assert!(node.index_is_right());
    assert_eq!(node.len(), there.len());
    for (i, edge) in there.iter().zip(node.edges()) {
      assert_eq!(edge.label(), self.label(*i));
      assert_eq!(edge.target().value(), Some(&V::of(*i)));
      assert_eq!(edge.child().is_none(), is_plain::<V>());
    }
    for component in self.components {
      let expected = there.binary_search_by(|i| self.components[*i].cmp(component));
      assert_eq!(node.search_owned(component), expected);
      assert_eq!(node.search::<[C]>(component), expected);
    }
  }

  /// Every change in a copy, at every place.
  fn check_copies(&self, node: &Local<C, V>, there: &[usize], new: usize) {
    let copy = |change| node.copy(Some(V::of(7)), change, &self.alloc).unwrap();
    self.check(&copy(Change::None), there);
    for at in 0..there.len() {
      let mut changed = there.to_vec();
      changed.remove(at);
      self.check(&copy(Change::Cut(at)), &changed);
      // The same edge again, but a new one.
      let copy = copy(Change::Put(at, self.edge(there[at])));
      self.check(&copy, there);
      let children = [&copy, node].map(|node| node.node().edges()[at].child());
      if let [Some(new), Some(old)] = children {
        assert!(!new.ptr_eq(old));
      }
    }
    let component = &self.components[new];
    if let Err(at) = there.binary_search_by(|i| self.components[*i].cmp(component)) {
      let mut changed = there.to_vec();
      changed.insert(at, new);
      self.check(&copy(Change::Add(at, self.edge(new))), &changed);
    }
    self.check(node, there);
  }
}

/// Puts edges with all of these components into a node, one after the other, and
/// takes them out again in another order.
fn check_edges<C: Ord + Clone + Debug>(components: &[C]) {
  check_edges_to::<C, u16>(components);
  check_edges_to::<C, Box<usize>>(components);
}

fn check_edges_to<C: Ord + Clone + Debug, V: Value>(components: &[C]) {
  let edges = Edges {
    components,
    alloc: BigAlloc::default(),
    value: PhantomData::<V>,
  };
  let count = components.len();
  let mut node = Link::with_room(0, &edges.alloc).unwrap();
  node.replace_value(Some(V::of(1000)));
  let mut there = Vec::new();
  for (i, component) in components.iter().enumerate() {
    if BORDERS.contains(&i) {
      edges.check_copies(&node, &there, i);
    }
    let at = node.node().search_owned(component).unwrap_err();
    there.insert(at, i);
    node.insert_edge(at, edges.edge(i)).unwrap();
    edges.check(&node, &there);
  }
  edges.check_copies(&node, &there, 0);
  // 7 has no divisor in common with the counts below.
  for i in (0..count).map(|i| (7 * i + 3) % count) {
    let at = there.iter().position(|there| *there == i).unwrap();
    there.remove(at);
    let edge = node.take_edge(at, &edges.alloc);
    assert_eq!(edge.label(), edges.label(i));
    drop(edge);
    edges.check(&node, &there);
  }
  assert_eq!(node.replace_value(None), Some(V::of(1000)));
  drop(node);
  edges.alloc.assert_empty();
}

#[test]
fn a_node_of_bytes_can_have_every_byte() {
  let count = if cfg!(miri) { 20 } else { 256 };
  let bytes: Vec<u8> = (0..=255u8)
    .map(|i| i.wrapping_mul(167).wrapping_add(13))
    .collect();
  check_edges(&bytes[..count]);
}

#[test]
fn a_node_can_have_any_components() {
  #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
  #[repr(align(128))]
  struct Aligned(u8);

  let count = if cfg!(miri) { 6 } else { 40 };
  let numbers = || (0..count).map(|i| (i * 27 + 5) % 41);
  check_edges(&numbers().collect::<Vec<u32>>());
  check_edges(
    &numbers()
      .map(|i| [1u64, 2, u64::from(i)])
      .collect::<Vec<_>>(),
  );
  check_edges(&numbers().map(|i| format!("{i:02}")).collect::<Vec<_>>());
  check_edges(&numbers().map(|i| Aligned(i as u8)).collect::<Vec<_>>());
  check_edges(&[()]);
}

#[test]
fn an_edge_is_split_and_joined_again() {
  let alloc = BigAlloc::default();
  let key: Vec<u8> = (10..50).collect();
  for len in [2, 3, 16, 17, 40] {
    for n in 1..len {
      // The other key goes on with a smaller component, or a larger one, or ends.
      for other in [Some(0), Some(200), None] {
        let whole = Label::copy_of(&key[..len], alloc.clone()).unwrap();
        let mut node = Local::with_room(1, &alloc).unwrap();
        node
          .insert_edge(0, Loose::leaf(whole, "old", &alloc).unwrap())
          .unwrap();
        let old = node.node().edges()[0].child().unwrap().clone();

        let rest = |other| Label::copy_of(&[other, 1], alloc.clone()).unwrap();
        // The same in a copy, before the node changes.
        let edge = &node.node().edges()[0];
        let middle = Loose::middle(edge, n, other.map(rest), "new", &alloc).unwrap();
        let copy = node.copy(None, Change::Put(0, middle), &alloc).unwrap();
        node
          .split_edge(0, n, other.map(rest), "new", &alloc)
          .unwrap();

        for node in [&copy, &node] {
          let edge = &node.node().edges()[0];
          assert_eq!(edge.label(), &key[..n]);
          assert!(edge.label_is_in_place());
          let middle = edge.child().unwrap().node();
          assert!(middle.index_is_right());
          assert!(middle.edges().iter().all(Edge::label_is_in_place));
          assert_eq!(middle.value(), other.is_none().then_some(&"new"));
          let mut edges = middle.edges().iter();
          if other == Some(0) {
            assert_eq!(edges.next().unwrap().label(), [0, 1]);
          }
          let below = edges.next().unwrap();
          assert_eq!(below.label(), &key[n..len]);
          assert!(below.child().unwrap().ptr_eq(&old));
          if other == Some(200) {
            let new = edges.next().unwrap();
            assert_eq!(new.label(), [200, 1]);
            assert_eq!(new.target().value(), Some(&"new"));
          }
          assert!(edges.next().is_none());
        }
        drop(copy);

        // Back to what it was. Perhaps the first half has kept the room for that.
        let below = usize::from(other == Some(0));
        let edge = &node.node().edges()[0];
        let low = &edge.child().unwrap().node().edges()[below];
        let room = edge.room_for(low, &alloc).unwrap();
        assert_eq!(room.is_some(), len > 16 && (n <= 16 || len > 2 * n));
        let allocations = alloc.allocations();
        let low = node.child_mut(0).take_edge(below, &alloc);
        drop(node.join_edge(0, low, room));
        assert_eq!(alloc.allocations(), allocations);
        let edge = &node.node().edges()[0];
        assert_eq!(edge.label(), &key[..len]);
        assert!(edge.label_is_in_place());
        assert!(edge.child().unwrap().ptr_eq(&old));
        drop((node, old));
        alloc.assert_empty();
      }
    }
  }
}

/// A plain value lies in the edge, comes into a node when a longer key needs one, and
/// goes back when that key goes.
#[test]
fn a_plain_value_needs_a_node_only_for_edges() {
  let alloc = BigAlloc::default();
  let label = |components: &[u8]| Label::copy_of(components, alloc.clone()).unwrap();
  let mut node = Local::with_room(2, &alloc).unwrap();
  let leaf = Loose::leaf(label(b"ab"), 'x', &alloc).unwrap();
  node.insert_edge(0, leaf).unwrap();
  let leaf = Loose::leaf(label(b"b"), 'y', &alloc).unwrap();
  node.insert_edge(1, leaf).unwrap();
  // Neither value has a block.
  assert_eq!(alloc.live(), 1);
  assert_eq!(node.replace_leaf(0, 'z'), 'x');

  // The same in a copy, before the node changes.
  let edge = Loose::below(&node.node().edges()[0], label(b"c"), 'c', &alloc).unwrap();
  let copy = node.copy(None, Change::Put(0, edge), &alloc).unwrap();
  node.split_leaf(0, label(b"c"), 'c', &alloc).unwrap();
  for node in [&copy, &node] {
    let edges = node.node().edges();
    assert_eq!(edges[0].label(), b"ab");
    let below = edges[0].child().unwrap().node();
    assert!(below.index_is_right());
    assert_eq!(below.value(), Some(&'z'));
    assert_eq!(below.len(), 1);
    assert_eq!(below.edges()[0].label(), b"c");
    assert_eq!(below.edges()[0].target().value(), Some(&'c'));
    assert_eq!(edges[1].target().value(), Some(&'y'));
  }

  // Back into the edge, from a node of ours and from one that is shared.
  let shared = node.node().edges()[0].child().unwrap().clone();
  for mut node in [copy, node] {
    let old = node.fold_node(0, &alloc);
    assert!(old.label().is_empty());
    drop(old);
    let edges = node.node().edges();
    assert_eq!(edges[0].label(), b"ab");
    assert!(edges[0].child().is_none());
    assert_eq!(edges[0].target().value(), Some(&'z'));
  }
  assert_eq!(shared.node().value(), Some(&'z'));
  assert_eq!(alloc.live(), 1);
  drop(shared);
  alloc.assert_empty();
}

/// Every function checks what it is given, and has changed nothing if it refuses it.
#[test]
fn wrong_arguments_are_refused() {
  let alloc = BigAlloc::default();
  let label = |components: &[u8]| Label::copy_of(components, alloc.clone()).unwrap();
  let leaf = |components: &[u8]| Loose::leaf(label(components), 9u32, &alloc).unwrap();
  let mut node = Local::with_room(2, &alloc).unwrap();
  node.insert_edge(0, leaf(b"b")).unwrap();
  node.insert_edge(1, leaf(b"def")).unwrap();

  let mut refuses = |edit: &dyn Fn(&mut Local<u8, u32>)| {
    assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut node))).is_err());
    let labels = node.node().edges().iter().map(Edge::label);
    assert!(labels.eq([b"b".as_slice(), b"def"]));
    assert!(node.node().index_is_right());
  };
  refuses(&|node| node.insert_edge(3, leaf(b"x")).unwrap());
  refuses(&|node| node.insert_edge(0, leaf(b"")).unwrap());
  refuses(&|node| drop(node.take_edge(2, &alloc)));
  refuses(&|node| {
    let _ = node.child_mut(2);
  });
  refuses(&|node| drop(node.split_edge(2, 1, None, 1, &alloc)));
  // There is a plain value behind each of the edges, and no node.
  for i in [0, 2] {
    refuses(&|node| {
      let _ = node.child_mut(i);
    });
    refuses(&|node| drop(node.fold_node(i, &alloc)));
  }
  refuses(&|node| {
    let _ = node.replace_leaf(2, 1);
  });
  refuses(&|node| node.split_leaf(2, label(b"x"), 1, &alloc).unwrap());
  for n in [0, 3, 4] {
    refuses(&|node| drop(node.split_edge(1, n, None, 1, &alloc)));
  }
  // There is room for 16 components. No more has been made, or not enough.
  refuses(&|node| drop(node.join_edge(1, leaf(&[b'g'; 14]), None)));
  refuses(&|node| {
    let room = Label::with_room(32, &alloc).unwrap();
    drop(node.join_edge(1, leaf(&[b'g'; 30]), Some(room)));
  });
  for change in [2, 3] {
    refuses(&|node| drop(node.copy(None, Change::Cut(change), &alloc)));
    refuses(&|node| drop(node.copy(None, Change::Put(change, leaf(b"x")), &alloc)));
  }
  refuses(&|node| drop(node.copy(None, Change::Add(3, leaf(b"x")), &alloc)));

  let other = node.clone();
  let mut refuses = |edit: &dyn Fn(&mut Local<u8, u32>)| {
    assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut node))).is_err());
    assert_eq!((other.node().len(), other.strong_count()), (2, 2));
  };
  refuses(&|node| node.insert_edge(0, leaf(b"a")).unwrap());
  refuses(&|node| drop(node.take_edge(0, &alloc)));
  refuses(&|node| {
    let _ = node.child_mut(0);
  });
  refuses(&|node| {
    let _ = node.replace_value(Some(1));
  });
  refuses(&|node| drop(node.split_edge(1, 1, None, 1, &alloc)));
  refuses(&|node| drop(node.join_edge(1, leaf(b"g"), None)));
  refuses(&|node| {
    let _ = node.replace_leaf(0, 1);
  });
  refuses(&|node| node.split_leaf(0, label(b"x"), 1, &alloc).unwrap());
  drop((node, other));
  alloc.assert_empty();
}

#[test]
fn a_node_has_room_for_what_comes_next() {
  let alloc = BigAlloc::default();
  let edge = |c: u8| Loose::leaf(Label::copy_of(&[c], alloc.clone()).unwrap(), (), &alloc).unwrap();
  let mut node = Local::with_room(0, &alloc).unwrap();
  let mut blocks = Vec::new();
  let last = if cfg!(miri) { 40 } else { 255 };
  for c in 0..=last {
    let before = alloc.allocations();
    node.insert_edge(usize::from(c), edge(c)).unwrap();
    if alloc.allocations() > before {
      blocks.push(usize::from(c));
    }
  }
  let expected = [0, 4, 8, 16, 32, 64, 128];
  assert_eq!(blocks, &expected[..blocks.len()]);
  assert!(blocks.len() >= 5);
  drop(node);
  alloc.assert_empty();
}

#[test]
fn large_and_overaligned_values_grow_copy_and_drop_across_all_layouts() {
  use crate::Utf8;

  #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
  #[repr(align(128))]
  struct AlignedComp(u8);

  #[derive(Clone, PartialEq, Eq, Debug)]
  #[repr(align(64))]
  struct AlignedVal(u8);

  fn check_byte_layout<P: Counter, C: Component + Debug, V: Clone + PartialEq + Debug>(
    make_c: impl Fn(u8) -> C,
    make_v: impl Fn(u8) -> V,
  ) {
    const { assert!(!Shape::<P, C, V, BigAlloc>::VALUE_IN_FRONT) };
    let alloc = BigAlloc::default();
    let mut node = Link::<P, C, V, BigAlloc>::with_room(0, &alloc).unwrap();
    node.replace_value(Some(make_v(250)));

    // Empty-room search_owned on VALUE_IN_FRONT == false.
    assert_eq!(node.node().search_owned(&make_c(0)), Err(0));

    // Grow across 0 -> 4 -> 8 -> 16 -> 32 edges while holding a value behind the edges.
    let count = if cfg!(miri) { 20u8 } else { 36u8 };
    for i in 0..count {
      let c = make_c(i);
      let at = node.node().search_owned(&c).unwrap_err();
      let label = Label::copy_of(&[c], alloc.clone()).unwrap();
      node
        .insert_edge(at, Loose::leaf(label, make_v(i), &alloc).unwrap())
        .unwrap();
      assert_eq!(node.node().value(), Some(&make_v(250)));
      assert!(node.node().index_is_right());
    }

    // Copy across table -> table (None, Put, Cut, Add) and table -> list (17 -> 16).
    let copy_none = node.copy(Some(make_v(251)), Change::None, &alloc).unwrap();
    assert_eq!(copy_none.node().value(), Some(&make_v(251)));
    assert_eq!(copy_none.node().len(), usize::from(count));
    assert!(copy_none.node().index_is_right());

    let copy_cut = node
      .copy(Some(make_v(252)), Change::Cut(0), &alloc)
      .unwrap();
    assert_eq!(copy_cut.node().len(), usize::from(count) - 1);
    assert!(copy_cut.node().index_is_right());

    let put_label = Label::copy_of(&[make_c(0)], alloc.clone()).unwrap();
    let copy_put = node
      .copy(
        Some(make_v(249)),
        Change::Put(0, Loose::leaf(put_label, make_v(248), &alloc).unwrap()),
        &alloc,
      )
      .unwrap();
    assert_eq!(copy_put.node().len(), usize::from(count));
    assert_eq!(copy_put.node().value(), Some(&make_v(249)));
    assert_eq!(
      copy_put.node().edges()[0].target().value(),
      Some(&make_v(248))
    );
    assert!(copy_put.node().index_is_right());

    let extra_c = make_c(200);
    let extra_at = node.node().search_owned(&extra_c).unwrap_err();
    let extra_label = Label::copy_of(&[extra_c], alloc.clone()).unwrap();
    let copy_add = node
      .copy(
        Some(make_v(253)),
        Change::Add(
          extra_at,
          Loose::leaf(extra_label, make_v(200), &alloc).unwrap(),
        ),
        &alloc,
      )
      .unwrap();
    assert_eq!(copy_add.node().len(), usize::from(count) + 1);
    assert!(copy_add.node().index_is_right());

    // Shrink in place down to 17, then copy with Change::Cut to cross 17 -> 16 (table -> list).
    while node.node().len() > 17 {
      let last = node.node().len() - 1;
      drop(node.take_edge(last, &alloc));
    }
    let copy_list = node
      .copy(Some(make_v(254)), Change::Cut(0), &alloc)
      .unwrap();
    assert_eq!(copy_list.node().len(), 16);
    assert!(copy_list.node().index_is_right());
    assert_eq!(copy_list.node().value(), Some(&make_v(254)));

    // Verify original `node` value & edges are intact.
    assert_eq!(node.node().value(), Some(&make_v(250)));
    assert_eq!(node.node().len(), 17);
    assert!(node.node().index_is_right());

    drop((copy_none, copy_cut, copy_put, copy_add, copy_list, node));
    alloc.assert_empty();
  }

  check_byte_layout::<RcKind, u8, [u64; 5]>(|i| i, |i| [u64::from(i); 5]);
  check_byte_layout::<ArcKind, u8, [u64; 5]>(|i| i, |i| [u64::from(i); 5]);
  check_byte_layout::<RcKind, u8, AlignedVal>(|i| i, AlignedVal);
  check_byte_layout::<ArcKind, u8, AlignedVal>(|i| i, AlignedVal);
  check_byte_layout::<RcKind, Utf8, [u64; 5]>(Utf8::new, |i| [u64::from(i); 5]);
  check_byte_layout::<ArcKind, Utf8, AlignedVal>(Utf8::new, AlignedVal);

  // Over-aligned component (align 128) + over-aligned value (align 64) + Drop component (`String`).
  let alloc = BigAlloc::default();
  let mut aligned =
    Link::<ArcKind, AlignedComp, AlignedVal, BigAlloc>::with_room(0, &alloc).unwrap();
  aligned.replace_value(Some(AlignedVal(99)));
  assert_eq!(aligned.node().search_owned(&AlignedComp(0)), Err(0));
  for i in 0u8..10 {
    let at = aligned.node().search_owned(&AlignedComp(i)).unwrap_err();
    let label = Label::copy_of(&[AlignedComp(i)], alloc.clone()).unwrap();
    aligned
      .insert_edge(at, Loose::leaf(label, AlignedVal(i), &alloc).unwrap())
      .unwrap();
    assert_eq!(aligned.node().value(), Some(&AlignedVal(99)));
    assert!(aligned.node().index_is_right());
  }
  let aligned_copy = aligned
    .copy(Some(AlignedVal(100)), Change::None, &alloc)
    .unwrap();
  assert_eq!(aligned_copy.node().value(), Some(&AlignedVal(100)));
  assert_eq!(aligned_copy.node().len(), 10);
  drop((aligned_copy, aligned));
  alloc.assert_empty();

  let mut strings =
    Link::<RcKind, std::string::String, [u64; 5], BigAlloc>::with_room(0, &alloc).unwrap();
  strings.replace_value(Some([7; 5]));
  for i in 0u8..10 {
    let key = format!("k{i:02}");
    let at = strings.node().search_owned(&key).unwrap_err();
    let label = Label::copy_of(&[key], alloc.clone()).unwrap();
    strings
      .insert_edge(at, Loose::leaf(label, [u64::from(i); 5], &alloc).unwrap())
      .unwrap();
    assert_eq!(strings.node().value(), Some(&[7; 5]));
  }
  let strings_copy = strings.copy(Some([8; 5]), Change::Cut(3), &alloc).unwrap();
  assert_eq!(strings_copy.node().len(), 9);
  assert_eq!(strings_copy.node().value(), Some(&[8; 5]));
  drop((strings_copy, strings));
  alloc.assert_empty();
}

#[test]
fn zst_components_with_and_without_drop_in_full_trie() {
  use crate::node::{Cursor, Root, SliceWalk};

  #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
  #[repr(align(128))]
  struct AlignedZst;

  // ZST with Drop: exact creation/drop accounting across splits, joins, snapshots, and teardown.
  std::thread_local! {
    static ZST_CREATED: Cell<usize> = const { Cell::new(0) };
    static ZST_DROPPED: Cell<usize> = const { Cell::new(0) };
  }

  #[derive(PartialEq, Eq, PartialOrd, Ord, Debug)]
  struct DropZst;

  impl DropZst {
    fn new() -> Self {
      ZST_CREATED.with(|c| c.set(c.get() + 1));
      Self
    }
  }

  impl Clone for DropZst {
    fn clone(&self) -> Self {
      Self::new()
    }
  }

  impl Drop for DropZst {
    fn drop(&mut self) {
      ZST_DROPPED.with(|c| c.set(c.get() + 1));
    }
  }

  const {
    assert!(size_of::<AlignedZst>() == 0 && !mem::needs_drop::<AlignedZst>());
    assert!(size_of::<DropZst>() == 0 && mem::needs_drop::<DropZst>());
  }

  // Aligned ZST without Drop: `block.firsts()` and `block.edges()` coincide at offset `FIRSTS`.
  let alloc = BigAlloc::default();
  let mut trie = Root::<RcKind, AlignedZst, u64, BigAlloc>::new_in(alloc.clone());
  for len in [20usize, 5, 2, 1, 0] {
    let key = vec![AlignedZst; len];
    assert_eq!(trie.insert(SliceWalk::new(&key), len as u64).unwrap(), None);
  }
  let snap = trie.clone();
  assert_eq!(
    trie.remove(SliceWalk::new(&[AlignedZst; 2])).unwrap(),
    Some(2)
  );
  assert_eq!(
    trie
      .delete_prefix(SliceWalk::new(&[AlignedZst; 5]))
      .unwrap(),
    2
  );
  assert_eq!(trie.len(), 2);
  assert_eq!(snap.len(), 5);
  let mut cursor = Cursor::<_, _, _, _, _, true>::new_in(std::alloc::Global);
  cursor.start(&snap);
  let mut lens = Vec::new();
  while let Some(&v) = cursor.next().unwrap() {
    lens.push((cursor.front_key().len(), v));
  }
  assert_eq!(lens, [(0, 0), (1, 1), (2, 2), (5, 5), (20, 20)]);
  drop((trie, snap));
  alloc.assert_empty();

  // ZST with Drop: exact creation/drop accounting across splits, joins, snapshots, and teardown.
  ZST_CREATED.with(|c| c.set(0));
  ZST_DROPPED.with(|c| c.set(0));
  {
    let mut drop_trie = Root::<ArcKind, DropZst, Box<usize>, BigAlloc>::new_in(alloc.clone());
    let k10: Vec<_> = (0..10).map(|_| DropZst::new()).collect();
    let k3: Vec<_> = (0..3).map(|_| DropZst::new()).collect();
    let k1: Vec<_> = (0..1).map(|_| DropZst::new()).collect();
    drop_trie
      .insert(SliceWalk::new(&k10), Box::new(10))
      .unwrap();
    drop_trie.insert(SliceWalk::new(&k3), Box::new(3)).unwrap();
    drop_trie.insert(SliceWalk::new(&k1), Box::new(1)).unwrap();
    let snap = drop_trie.clone();
    assert_eq!(
      drop_trie.remove(SliceWalk::new(&k3)).unwrap(),
      Some(Box::new(3))
    );
    assert_eq!(snap.len(), 3);
    assert_eq!(drop_trie.len(), 2);
  }
  let created = ZST_CREATED.with(Cell::get);
  let dropped = ZST_DROPPED.with(Cell::get);
  assert!(created > 14);
  assert_eq!(dropped, created);
  alloc.assert_empty();
}
