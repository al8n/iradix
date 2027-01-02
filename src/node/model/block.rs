//! A node like that of the real `block.rs`, with the same functions. See there for
//! what they do. None of these fails, and none asks how much room there is.

use core::{alloc::Allocator, cmp::Ordering, marker::PhantomData, mem, ops::Deref};
use std::{rc::Rc, vec::Vec};

use super::{
  bytes::{copy_plain, is_plain},
  count::Counter,
  room::NoRoom,
};
use crate::{Component, RadixKey};

pub(crate) struct Label<C, A>(Vec<C>, PhantomData<A>);

impl<C, A> Label<C, A> {
  pub(super) fn collect(components: impl Iterator<Item = C>, _: A) -> Result<Self, NoRoom> {
    Ok(Self(components.collect(), PhantomData))
  }

  pub(super) fn copy_of(components: &[C], _: A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    Ok(Self(components.to_vec(), PhantomData))
  }
}

impl<C, A> Deref for Label<C, A> {
  type Target = [C];

  fn deref(&self) -> &[C] {
    &self.0
  }
}

pub(crate) type Room<'a, C, A> = Option<Label<C, &'a A>>;

pub(crate) enum Target<'a, P: Counter, C, V, A: Allocator> {
  Node(Node<'a, P, C, V, A>),
  Value(&'a V),
}

impl<P: Counter, C, V, A: Allocator> Clone for Target<'_, P, C, V, A> {
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Target<'_, P, C, V, A> {}

impl<'a, P: Counter, C, V, A: Allocator> Target<'a, P, C, V, A> {
  pub(crate) fn value(self) -> Option<&'a V> {
    match self {
      Self::Node(node) => node.value(),
      Self::Value(value) => Some(value),
    }
  }

  pub(crate) fn copy_value(self) -> Option<V> {
    if is_plain::<V>() {
      self.value().map(copy_plain)
    } else {
      None
    }
  }

  pub(crate) fn with_edges(self) -> Option<Node<'a, P, C, V, A>> {
    match self {
      Self::Node(node) if node.len() > 0 => Some(node),
      _ => None,
    }
  }

  pub(crate) fn len(self) -> usize {
    match self {
      Self::Node(node) => node.len(),
      Self::Value(_) => 0,
    }
  }
}

enum End<P: Counter, C, V, A: Allocator> {
  Node(Link<P, C, V, A>),
  /// Only for a plain `V`.
  Value(V),
}

impl<P: Counter, C, V, A: Allocator> Clone for End<P, C, V, A> {
  fn clone(&self) -> Self {
    match self {
      Self::Node(link) => Self::Node(link.clone()),
      Self::Value(value) => Self::Value(copy_plain(value)),
    }
  }
}

pub(crate) struct Edge<P: Counter, C, V, A: Allocator> {
  label: Vec<C>,
  end: End<P, C, V, A>,
}

impl<P: Counter, C, V, A: Allocator> Edge<P, C, V, A> {
  pub(crate) fn label(&self) -> &[C] {
    &self.label
  }

  pub(crate) fn label_len(&self) -> usize {
    self.label.len()
  }

  pub(crate) fn label_is_in_place(&self) -> bool {
    true
  }

  pub(crate) fn room_for<'a>(&self, _: &Self, _: &'a A) -> Result<Room<'a, C, A>, NoRoom> {
    Ok(None)
  }

  /// Labels are compared one component after the other here.
  pub(crate) fn word(&self) -> Option<u128> {
    None
  }

  pub(crate) fn target(&self) -> Target<'_, P, C, V, A> {
    match &self.end {
      End::Node(link) => Target::Node(link.node()),
      End::Value(value) => Target::Value(value),
    }
  }

  pub(crate) fn child(&self) -> Option<&Link<P, C, V, A>> {
    match &self.end {
      End::Node(link) => Some(link),
      End::Value(_) => None,
    }
  }
}

impl<P: Counter, C: Clone, V, A: Allocator> Clone for Edge<P, C, V, A> {
  fn clone(&self) -> Self {
    Self {
      label: self.label.clone(),
      end: self.end.clone(),
    }
  }
}

pub(crate) struct Loose<'a, P: Counter, C, V, A: Allocator> {
  edge: Edge<P, C, V, A>,
  alloc: PhantomData<&'a A>,
}

impl<'a, P: Counter, C, V, A: Allocator> Loose<'a, P, C, V, A> {
  fn new(label: Vec<C>, end: End<P, C, V, A>) -> Self {
    Self {
      edge: Edge { label, end },
      alloc: PhantomData,
    }
  }

  pub(crate) fn leaf(label: Label<C, A>, value: V, alloc: &'a A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let end = if is_plain::<V>() {
      End::Value(value)
    } else {
      End::Node(Link::leaf(value, alloc)?)
    };
    Ok(Self::new(label.0, end))
  }

  pub(crate) fn copy_of(edge: &Edge<P, C, V, A>, _: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let Edge { label, end } = edge.clone();
    Ok(Self::new(label, end))
  }

  pub(crate) fn to_value(edge: &Edge<P, C, V, A>, value: V, _: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    Ok(Self::new(edge.label.clone(), End::Value(value)))
  }

  pub(crate) fn below(
    edge: &Edge<P, C, V, A>,
    rest: Label<C, A>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    let mut above = Link::over(edge.clone(), alloc)?;
    above.split_leaf(0, rest, value, alloc)?;
    Ok(above.take_edge(0, alloc))
  }

  pub(crate) fn joined(
    up: &Edge<P, C, V, A>,
    low: &Edge<P, C, V, A>,
    _: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let label = [up.label(), low.label()].concat();
    Ok(Self::new(label, low.end.clone()))
  }

  pub(crate) fn middle(
    edge: &Edge<P, C, V, A>,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Component,
    A: Clone,
  {
    let mut above = Link::over(edge.clone(), alloc)?;
    above.split_edge(0, n, rest, value, alloc)?;
    Ok(above.take_edge(0, alloc))
  }
}

pub(crate) enum Change<'a, P: Counter, C, V, A: Allocator> {
  None,
  Cut(usize),
  Put(usize, Loose<'a, P, C, V, A>),
  Add(usize, Loose<'a, P, C, V, A>),
}

struct Body<P: Counter, C, V, A: Allocator> {
  value: Option<V>,
  edges: Vec<Edge<P, C, V, A>>,
  alloc: A,
}

pub(crate) struct Link<P: Counter, C, V, A: Allocator> {
  body: Rc<Body<P, C, V, A>>,
  /// The real count is not used here.
  count: PhantomData<P>,
}

impl<P: Counter, C, V, A: Allocator> Clone for Link<P, C, V, A> {
  fn clone(&self) -> Self {
    Self {
      body: self.body.clone(),
      count: PhantomData,
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Link<P, C, V, A> {
  fn body_mut(&mut self) -> &mut Body<P, C, V, A> {
    Rc::get_mut(&mut self.body).expect("a shared node is never changed")
  }

  pub(crate) fn node(&self) -> Node<'_, P, C, V, A> {
    Node(&self.body)
  }

  pub(crate) fn is_ours(&self) -> bool {
    self.strong_count() == 1
  }

  pub(crate) fn strong_count(&self) -> usize {
    Rc::strong_count(&self.body)
  }

  pub(crate) fn with_room(_: usize, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let body = Body {
      value: None,
      edges: Vec::new(),
      alloc: alloc.clone(),
    };
    Ok(Self {
      body: Rc::new(body),
      count: PhantomData,
    })
  }

  /// A node with this edge and nothing else.
  fn over(edge: Edge<P, C, V, A>, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let mut link = Self::with_room(1, alloc)?;
    link.body_mut().edges.push(edge);
    Ok(link)
  }

  pub(crate) fn leaf(value: V, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let mut link = Self::with_room(0, alloc)?;
    link.replace_value(Some(value));
    Ok(link)
  }

  pub(crate) fn copy(
    &self,
    value: Option<V>,
    change: Change<'_, P, C, V, A>,
    alloc: &A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    let mut copy = Self::with_room(0, alloc)?;
    let body = copy.body_mut();
    body.value = value;
    body.edges = self.body.edges.clone();
    match change {
      Change::None => {}
      Change::Cut(i) => drop(body.edges.remove(i)),
      Change::Put(i, new) => body.edges[i] = new.edge,
      Change::Add(at, new) => body.edges.insert(at, new.edge),
    }
    Ok(copy)
  }

  pub(crate) fn insert_edge(
    &mut self,
    at: usize,
    new: Loose<'_, P, C, V, A>,
  ) -> Result<(), NoRoom> {
    self.body_mut().edges.insert(at, new.edge);
    Ok(())
  }

  pub(crate) fn split_edge<'a>(
    &mut self,
    i: usize,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &'a A,
  ) -> Result<Room<'a, C, A>, NoRoom>
  where
    C: Component,
    A: Clone,
  {
    let mut middle = Self::with_room(2, alloc)?;
    let edge = &mut self.body_mut().edges[i];
    let low = Edge {
      label: edge.label.split_off(n),
      end: edge.end.clone(),
    };
    let below = middle.body_mut();
    match rest {
      None => below.value = Some(value),
      Some(rest) => below.edges.push(Loose::leaf(rest, value, alloc)?.edge),
    }
    let is_behind = |new: &Edge<P, C, V, A>| new.label[0].order(&low.label[0]).is_lt();
    let at = usize::from(below.edges.first().is_some_and(is_behind));
    below.edges.insert(at, low);
    edge.end = End::Node(middle);
    Ok(None)
  }

  pub(crate) fn split_leaf(
    &mut self,
    i: usize,
    rest: Label<C, A>,
    value: V,
    alloc: &A,
  ) -> Result<(), NoRoom>
  where
    A: Clone,
  {
    let edge = &mut self.body_mut().edges[i];
    let leaf = Loose::leaf(rest, value, alloc)?.edge;
    let mut above = Self::over(leaf, alloc)?;
    above.replace_value(edge.target().copy_value());
    assert!(edge.child().is_none(), "a value");
    edge.end = End::Node(above);
    Ok(())
  }

  pub(crate) fn child_mut(&mut self, i: usize) -> &mut Self {
    match &mut self.body_mut().edges[i].end {
      End::Node(link) => link,
      End::Value(_) => panic!("a node"),
    }
  }

  pub(crate) fn replace_leaf(&mut self, i: usize, value: V) -> V {
    match &mut self.body_mut().edges[i].end {
      End::Node(_) => panic!("a value"),
      End::Value(old) => mem::replace(old, value),
    }
  }

  pub(crate) fn fold_node<'a>(&mut self, i: usize, _: &'a A) -> Loose<'a, P, C, V, A> {
    let edge = &mut self.body_mut().edges[i];
    let value = edge.target().copy_value().expect("a plain value");
    Loose::new(Vec::new(), mem::replace(&mut edge.end, End::Value(value)))
  }

  pub(crate) fn replace_value(&mut self, value: Option<V>) -> Option<V> {
    mem::replace(&mut self.body_mut().value, value)
  }

  pub(crate) fn take_edge<'a>(&mut self, i: usize, _: &'a A) -> Loose<'a, P, C, V, A> {
    let Edge { label, end } = self.body_mut().edges.remove(i);
    Loose::new(label, end)
  }

  pub(crate) fn join_edge<'a>(
    &mut self,
    i: usize,
    low: Loose<'a, P, C, V, A>,
    room: Room<'a, C, A>,
  ) -> (Loose<'a, P, C, V, A>, Room<'a, C, A>) {
    let edge = &mut self.body_mut().edges[i];
    edge.label.extend(low.edge.label);
    let old = mem::replace(&mut edge.end, low.edge.end);
    (Loose::new(Vec::new(), old), room)
  }

  pub(crate) fn clear_edges(&mut self) -> Vec<Edge<P, C, V, A>> {
    mem::take(&mut self.body_mut().edges)
  }
}

pub(crate) struct Node<'a, P: Counter, C, V, A: Allocator>(&'a Body<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Clone for Node<'_, P, C, V, A> {
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Node<'_, P, C, V, A> {}

impl<'a, P: Counter, C, V, A: Allocator> Node<'a, P, C, V, A> {
  pub(crate) fn value(self) -> Option<&'a V> {
    self.0.value.as_ref()
  }

  pub(crate) fn edges(self) -> &'a [Edge<P, C, V, A>] {
    &self.0.edges
  }

  pub(crate) fn ptr_eq(self, other: Self) -> bool {
    core::ptr::eq(self.0, other.0)
  }

  pub(crate) fn len(self) -> usize {
    self.0.edges.len()
  }

  pub(crate) fn child(self, i: usize) -> Self {
    self.0.edges[i].child().expect("a node").node()
  }

  pub(crate) fn allocator(self) -> &'a A {
    &self.0.alloc
  }

  fn search_by(self, compare: impl Fn(&C) -> Ordering) -> Result<usize, usize> {
    let edges = &self.0.edges;
    let at = edges.partition_point(|edge| compare(&edge.label[0]).is_lt());
    match edges.get(at) {
      Some(edge) if compare(&edge.label[0]).is_eq() => Ok(at),
      _ => Err(at),
    }
  }

  pub(crate) fn search<K>(self, first: K::Component<'_>) -> Result<usize, usize>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    self.search_by(|stored| K::compare(stored, first.clone()))
  }

  pub(crate) fn search_owned(self, first: &C) -> Result<usize, usize>
  where
    C: Component,
  {
    self.search_by(|stored| stored.order(first))
  }

  pub(crate) fn index_is_right(self) -> bool {
    true
  }
}
