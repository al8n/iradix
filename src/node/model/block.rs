//! A node like that of the real `block.rs`, with the same functions. See there for
//! what they do. None of these fails, and none asks how much room there is.

use core::{alloc::Allocator, cmp::Ordering, marker::PhantomData, mem, ops::Deref};
use std::{rc::Rc, vec::Vec};

use super::{count::Counter, room::NoRoom};
use crate::RadixKey;

pub(crate) struct Label<C, A>(Vec<C>, PhantomData<A>);

impl<C, A> Label<C, A> {
  pub(super) fn collect(components: impl Iterator<Item = C>, _: A) -> Result<Self, NoRoom> {
    Ok(Self(components.collect(), PhantomData))
  }
}

impl<C, A> Deref for Label<C, A> {
  type Target = [C];

  fn deref(&self) -> &[C] {
    &self.0
  }
}

pub(crate) struct Edge<P: Counter, C, V, A: Allocator> {
  label: Vec<C>,
  child: Link<P, C, V, A>,
}

impl<P: Counter, C, V, A: Allocator> Edge<P, C, V, A> {
  pub(crate) fn label(&self) -> &[C] {
    &self.label
  }

  pub(crate) fn child(&self) -> &Link<P, C, V, A> {
    &self.child
  }
}

impl<P: Counter, C: Clone, V, A: Allocator> Clone for Edge<P, C, V, A> {
  fn clone(&self) -> Self {
    Self {
      label: self.label.clone(),
      child: self.child.clone(),
    }
  }
}

pub(crate) struct Loose<'a, P: Counter, C, V, A: Allocator> {
  edge: Edge<P, C, V, A>,
  alloc: PhantomData<&'a A>,
}

impl<'a, P: Counter, C, V, A: Allocator> Loose<'a, P, C, V, A> {
  fn new(label: Vec<C>, child: Link<P, C, V, A>) -> Self {
    Self {
      edge: Edge { label, child },
      alloc: PhantomData,
    }
  }

  pub(crate) fn label(&self) -> &[C] {
    self.edge.label()
  }

  pub(crate) fn leaf(label: Label<C, A>, value: V, alloc: &'a A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    Ok(Self::new(label.0, Link::leaf(value, alloc)?))
  }

  pub(crate) fn copy_of(edge: &Edge<P, C, V, A>, _: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let Edge { label, child } = edge.clone();
    Ok(Self::new(label, child))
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
    Ok(Self::new(label, low.child.clone()))
  }

  pub(crate) fn middle(
    edge: &Edge<P, C, V, A>,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Ord + Clone,
    A: Clone,
  {
    let mut above = Link::with_room(0, alloc)?;
    above.body_mut().edges.push(edge.clone());
    above.split_edge(0, n, rest, value, alloc)?;
    let edge = above.body_mut().edges.remove(0);
    Ok(Self::new(edge.label, edge.child))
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

  pub(crate) fn reserve_label(&mut self, _: usize, _: usize) -> Result<(), NoRoom> {
    Ok(())
  }

  pub(crate) fn insert_edge(
    &mut self,
    at: usize,
    new: Loose<'_, P, C, V, A>,
  ) -> Result<(), NoRoom> {
    self.body_mut().edges.insert(at, new.edge);
    Ok(())
  }

  pub(crate) fn split_edge(
    &mut self,
    i: usize,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &A,
  ) -> Result<(), NoRoom>
  where
    C: Ord,
    A: Clone,
  {
    let middle = Self::with_room(0, alloc)?;
    let edge = &mut self.body_mut().edges[i];
    let label = edge.label.split_off(n);
    let child = mem::replace(&mut edge.child, middle);
    let below = edge.child.body_mut();
    below.edges.push(Edge { label, child });
    match rest {
      None => below.value = Some(value),
      Some(rest) => {
        let at = usize::from(rest[0] > below.edges[0].label[0]);
        let child = Self::leaf(value, alloc)?;
        below.edges.insert(
          at,
          Edge {
            label: rest.0,
            child,
          },
        );
      }
    }
    Ok(())
  }

  pub(crate) fn child_mut(&mut self, i: usize) -> &mut Self {
    &mut self.body_mut().edges[i].child
  }

  pub(crate) fn replace_value(&mut self, value: Option<V>) -> Option<V> {
    mem::replace(&mut self.body_mut().value, value)
  }

  pub(crate) fn take_edge<'a>(&mut self, i: usize, _: &'a A) -> Loose<'a, P, C, V, A> {
    let Edge { label, child } = self.body_mut().edges.remove(i);
    Loose::new(label, child)
  }

  pub(crate) fn join_edge<'a>(
    &mut self,
    i: usize,
    low: Loose<'a, P, C, V, A>,
  ) -> Loose<'a, P, C, V, A> {
    let edge = &mut self.body_mut().edges[i];
    edge.label.extend(low.edge.label);
    let old = mem::replace(&mut edge.child, low.edge.child);
    Loose::new(Vec::new(), old)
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

  pub(crate) fn len(self) -> usize {
    self.0.edges.len()
  }

  pub(crate) fn child(self, i: usize) -> Self {
    self.0.edges[i].child.node()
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
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.search_by(|stored| K::compare(stored, first.clone()))
  }

  pub(crate) fn search_owned(self, first: &C) -> Result<usize, usize>
  where
    C: Ord,
  {
    self.search_by(|stored| stored.cmp(first))
  }

  pub(crate) fn index_is_right(self) -> bool {
    true
  }
}
