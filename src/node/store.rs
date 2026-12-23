//! What a node can do, over a value and two vectors.
//!
//! Nothing outside this file knows how a node is built. The functions on [`Link`]
//! come in two halves, and an edit uses them in this order:
//!
//! - **What can fail:** user code (`Clone` and `Ord` of components, the allocator)
//!   and allocations. Until such a function returns `Ok` nothing has changed, and
//!   what was handed over is dropped.
//! - **What only moves.** These functions run no user code and allocate nothing.
//!
//! Every function that changes a node asserts that nobody else has a link to it,
//! and checks the indexes and lengths that it is given: they come from the
//! comparisons of a user type.

use core::{
  alloc::{AllocError, Allocator, Layout},
  cmp::Ordering,
  iter::Peekable,
  marker::PhantomData,
  mem,
};
use std::{alloc::handle_alloc_error, vec::Vec};

use super::{
  label::Label,
  ptr::{Counter, Link},
};
use crate::RadixKey;

/// With more edges than this a node keeps their first components packed side by
/// side. A search in fewer edges touches only a cache line or two anyway, and the
/// index would be one more allocation for each copy.
///
/// Components with a destructor get no index. It would hold clones of them, and to
/// drop one is user code in the middle of a removal.
const INDEX_ABOVE: usize = 8;

/// The allocator had no room for this layout. Nothing has changed.
#[derive(Debug)]
pub(crate) struct NoRoom(Layout);

impl NoRoom {
  #[inline]
  pub(super) const fn new(layout: Layout) -> Self {
    Self(layout)
  }

  /// For a vector that could not grow to `len` items.
  #[cold]
  fn for_items<T>(len: usize) -> Self {
    Self(Layout::array::<T>(len).expect("capacity overflow"))
  }
}

impl From<NoRoom> for AllocError {
  #[inline]
  fn from(_: NoRoom) -> Self {
    Self
  }
}

/// For the functions that do not report a full allocator.
#[inline]
pub(crate) fn or_abort<T>(result: Result<T, NoRoom>) -> T {
  match result {
    Ok(value) => value,
    Err(NoRoom(layout)) => handle_alloc_error(layout),
  }
}

/// Makes room for `more` items, and for some that come later.
///
/// Unlike `reserve`, `try_reserve` is a call also when there is room. So this looks
/// first.
#[inline]
pub(super) fn reserve<T, A: Allocator>(vec: &mut Vec<T, A>, more: usize) -> Result<(), NoRoom> {
  if more <= vec.capacity() - vec.len() {
    return Ok(());
  }
  grow(vec, more)
}

#[cold]
fn grow<T, A: Allocator>(vec: &mut Vec<T, A>, more: usize) -> Result<(), NoRoom> {
  match vec.try_reserve(more) {
    Ok(()) => Ok(()),
    Err(_) => Err(NoRoom::for_items::<T>(vec.len().saturating_add(more))),
  }
}

/// Makes room for `more` items and no others.
#[inline]
pub(super) fn reserve_exact<T, A: Allocator>(
  vec: &mut Vec<T, A>,
  more: usize,
) -> Result<(), NoRoom> {
  if more <= vec.capacity() - vec.len() {
    return Ok(());
  }
  match vec.try_reserve_exact(more) {
    Ok(()) => Ok(()),
    Err(_) => Err(NoRoom::for_items::<T>(vec.len().saturating_add(more))),
  }
}

/// Collects what is left of a key.
#[inline]
pub(super) fn rest_of<'k, K, I, A>(
  key: &mut Peekable<I>,
  alloc: &A,
) -> Result<Label<K::Owned, A>, NoRoom>
where
  K: RadixKey + ?Sized + 'k,
  I: Iterator<Item = K::Component<'k>>,
  A: Allocator + Clone,
{
  Label::from_iter_in(key.map(K::to_owned), alloc.clone())
}

/// What a block holds beside its count and its allocator.
pub(super) struct Body<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  value: Option<V>,
  /// Sorted by first component, if the key type is honest.
  edges: Vec<Edge<P, C, V, A>, A>,
  /// The index: `firsts[i]` is the first component of `edges[i]`. There is none
  /// with [`INDEX_ABOVE`] edges or fewer, and for components with a destructor.
  firsts: Option<Vec<C, A>>,
}

/// The way from a node to one below it. The label is never empty.
pub(crate) struct Edge<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  pub(super) label: Label<C, A>,
  pub(super) child: Link<P, C, V, A>,
}

impl<P: Counter, C, V, A: Allocator> Edge<P, C, V, A> {
  #[inline]
  pub(crate) fn label(&self) -> &[C] {
    self.label.as_slice()
  }

  #[inline]
  pub(crate) fn child(&self) -> &Link<P, C, V, A> {
    &self.child
  }

  /// A copy that shares the child.
  #[inline]
  fn try_clone(&self) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    Ok(Self {
      label: self.label.try_clone()?,
      child: self.child.clone(),
    })
  }
}

impl<P: Counter, C, V, A: Allocator> Body<P, C, V, A> {
  fn with_room(value: Option<V>, room: usize, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let mut body = Self {
      value,
      edges: Vec::new_in(alloc.clone()),
      firsts: None,
    };
    reserve_exact(&mut body.edges, room)?;
    Ok(body)
  }

  #[inline]
  pub(super) fn has_no_edges(&self) -> bool {
    self.edges.is_empty()
  }

  /// The edges of a dying node, whose index does not matter any more.
  #[inline]
  pub(super) fn dying_edges(&mut self) -> &mut Vec<Edge<P, C, V, A>, A> {
    &mut self.edges
  }

  const fn has_index(len: usize) -> bool {
    len > INDEX_ABOVE && !mem::needs_drop::<C>()
  }

  /// Copies these edges behind the others. There is room for them.
  fn push_copies(&mut self, edges: &[Edge<P, C, V, A>]) -> Result<(), NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    for edge in edges {
      self.edges.push(edge.try_clone()?);
    }
    Ok(())
  }

  /// Builds the index of a node that is complete but for it.
  fn build_index(&mut self) -> Result<(), NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    if Self::has_index(self.edges.len()) {
      let mut firsts = Vec::new_in(self.edges.allocator().clone());
      reserve_exact(&mut firsts, self.edges.len())?;
      firsts.extend(self.edges.iter().map(|edge| edge.label[0].clone()));
      self.firsts = Some(firsts);
    }
    Ok(())
  }

  /// Makes everything that the index needs for an edge more at `at`.
  fn plan_index(&mut self, at: usize, first: &C) -> Result<IndexChange<C, A>, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    let len = self.edges.len() + 1;
    if !Self::has_index(len) {
      return Ok(IndexChange::None);
    }
    if let Some(firsts) = &mut self.firsts {
      let first = first.clone();
      reserve(firsts, 1)?;
      return Ok(IndexChange::Add(first));
    }
    let mut firsts = Vec::new_in(self.edges.allocator().clone());
    reserve_exact(&mut firsts, len)?;
    let (before, behind) = self.edges.split_at(at);
    firsts.extend(before.iter().map(|edge| edge.label[0].clone()));
    firsts.push(first.clone());
    firsts.extend(behind.iter().map(|edge| edge.label[0].clone()));
    Ok(IndexChange::Build(firsts))
  }

  #[cfg(test)]
  fn index_is_right(&self) -> bool
  where
    C: PartialEq,
  {
    match &self.firsts {
      Some(firsts) => {
        let expected = self.edges.iter().map(|edge| &edge.label[0]);
        Self::has_index(self.edges.len()) && firsts.iter().eq(expected)
      }
      None => !Self::has_index(self.edges.len()),
    }
  }
}

/// What one edge more does to the index, with the room made for it.
enum IndexChange<C, A: Allocator> {
  None,
  /// There are now enough edges for one.
  Build(Vec<C, A>),
  Add(C),
}

/// A node to read.
pub(crate) struct Node<'a, P, C, V, A>(&'a Body<P, C, V, A>)
where
  P: Counter,
  A: Allocator;

impl<P: Counter, C, V, A: Allocator> Clone for Node<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Node<'_, P, C, V, A> {}

impl<'a, P: Counter, C, V, A: Allocator> Node<'a, P, C, V, A> {
  #[inline]
  pub(crate) fn value(self) -> Option<&'a V> {
    self.0.value.as_ref()
  }

  #[inline]
  pub(crate) fn edges(self) -> &'a [Edge<P, C, V, A>] {
    &self.0.edges
  }

  /// The number of edges.
  #[inline]
  pub(crate) fn len(self) -> usize {
    self.0.edges.len()
  }

  /// The node behind edge `i`.
  #[inline]
  pub(crate) fn child(self, i: usize) -> Self {
    self.0.edges[i].child.node()
  }

  /// The allocator of this trie.
  #[inline]
  pub(crate) fn allocator(self) -> &'a A {
    self.0.edges.allocator()
  }

  /// `Ok`: the edge whose label begins with `first`. `Err`: the index that such an
  /// edge would have. `compare` says how `first` lies to a stored component.
  #[inline]
  fn search_by(self, mut compare: impl FnMut(&C) -> Ordering) -> Result<usize, usize> {
    match &self.0.firsts {
      Some(firsts) => firsts.binary_search_by(compare),
      None => {
        let compare = |edge: &Edge<P, C, V, A>| compare(edge.label.first_component());
        self.0.edges.binary_search_by(compare)
      }
    }
  }

  /// The search for a component of a key.
  #[inline]
  pub(crate) fn search<K>(self, first: K::Component<'_>) -> Result<usize, usize>
  where
    K: RadixKey<Owned = C> + ?Sized,
  {
    self.search_by(|stored| K::compare(stored, first.clone()))
  }

  /// The search for a stored component. It agrees with [`search`](Self::search),
  /// because `compare` agrees with the order of `Owned`.
  #[inline]
  pub(crate) fn search_owned(self, first: &C) -> Result<usize, usize>
  where
    C: Ord,
  {
    self.search_by(|stored| stored.cmp(first))
  }

  #[cfg(test)]
  pub(super) fn index_is_right(self) -> bool
  where
    C: PartialEq,
  {
    self.0.index_is_right()
  }
}

/// An edge in hand, in no node. Its drop frees it, so no failure can lose one.
pub(crate) struct Loose<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  edge: Edge<P, C, V, A>,
  /// The index that a node does not need any more without this edge. It is freed
  /// with the edge, when the trie is right.
  #[allow(dead_code, reason = "it is there for its drop")]
  index: Option<Vec<C, A>>,
  /// The allocator of the trie. Here the label has one of its own.
  alloc: PhantomData<&'a A>,
}

impl<'a, P: Counter, C, V, A: Allocator> Loose<'a, P, C, V, A> {
  #[inline]
  fn of(edge: Edge<P, C, V, A>) -> Self {
    Self {
      edge,
      index: None,
      alloc: PhantomData,
    }
  }

  #[inline]
  pub(crate) fn label(&self) -> &[C] {
    self.edge.label()
  }

  /// To a new node that has only a value.
  #[inline]
  pub(crate) fn leaf(label: Label<C, A>, value: V, alloc: &'a A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    let child = Link::leaf(value, alloc)?;
    Ok(Self::of(Edge { label, child }))
  }

  /// To this node.
  #[cfg(test)]
  pub(super) fn to(label: Label<C, A>, child: Link<P, C, V, A>, _: &'a A) -> Self {
    Self::of(Edge { label, child })
  }

  /// A copy that shares the child.
  #[inline]
  pub(crate) fn copy_of(edge: &Edge<P, C, V, A>, _: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    edge.try_clone().map(Self::of)
  }

  /// A copy of `up` and `low` in one, which shares the child of `low`.
  pub(crate) fn joined(
    up: &Edge<P, C, V, A>,
    low: &Edge<P, C, V, A>,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    let label = Label::joined_in(up.label(), low.label(), alloc.clone())?;
    let child = low.child.clone();
    Ok(Self::of(Edge { label, child }))
  }

  /// A copy of `edge` with a new node after `n` components. That node gets
  /// `value`, or a leaf with `value` behind `rest`, and shares the old child.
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
    let Middle { mut link, new } = Middle::new(edge, n, rest, value, alloc)?;
    let (head, tail) = edge.label().split_at(n);
    let label = Label::from_slice_cloned_in(head, alloc.clone())?;
    let tail = Label::from_slice_cloned_in(tail, alloc.clone())?;
    new.fill(&mut link, tail, edge.child.clone());
    Ok(Self::of(Edge { label, child: link }))
  }
}

/// A node that will stand in the middle of an edge, with the room for its edges.
struct Middle<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  link: Link<P, C, V, A>,
  new: MiddleEdge<P, C, V, A>,
}

/// The edge that a new key brings into a middle node, beside the old one.
enum MiddleEdge<P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  /// The key ends at the node, which has the value.
  None,
  Before(Edge<P, C, V, A>),
  Behind(Edge<P, C, V, A>),
}

impl<P: Counter, C, V, A: Allocator + Clone> Middle<P, C, V, A> {
  /// For the place after `n` components of `edge`.
  fn new(
    edge: &Edge<P, C, V, A>,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &A,
  ) -> Result<Self, NoRoom>
  where
    C: Ord,
  {
    let label = edge.label();
    assert!(0 < n && n < label.len());
    let Some(rest) = rest else {
      let body = Body::with_room(Some(value), 1, alloc)?;
      let link = Link::try_new(body, alloc)?;
      let new = MiddleEdge::None;
      return Ok(Self { link, new });
    };
    let is_before = rest[0] < label[n];
    let child = Link::leaf(value, alloc)?;
    let link = Link::with_room(2, alloc)?;
    let new = Edge { label: rest, child };
    let new = if is_before {
      MiddleEdge::Before(new)
    } else {
      MiddleEdge::Behind(new)
    };
    Ok(Self { link, new })
  }
}

impl<P: Counter, C, V, A: Allocator> MiddleEdge<P, C, V, A> {
  /// Gives the middle node its edges, the old one with this label and child. Only
  /// moves.
  fn fill(self, middle: &mut Link<P, C, V, A>, label: Label<C, A>, child: Link<P, C, V, A>) {
    let edges = &mut middle.body_mut().edges;
    let old = Edge { label, child };
    match self {
      Self::None => edges.push(old),
      Self::Before(new) => edges.extend([new, old]),
      Self::Behind(new) => edges.extend([old, new]),
    }
  }
}

/// The one thing that is different in a copy.
pub(crate) enum Change<'a, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  None,
  /// This edge is not there.
  Cut(usize),
  /// This edge has another one in its place.
  Put(usize, Loose<'a, P, C, V, A>),
  /// There is one edge more, at this index.
  Add(usize, Loose<'a, P, C, V, A>),
}

impl<P: Counter, C, V, A: Allocator> Link<P, C, V, A> {
  #[inline]
  pub(crate) fn node(&self) -> Node<'_, P, C, V, A> {
    Node(self.body())
  }

  // ---- What can fail.

  /// A node without a value and without edges, with room for this many edges.
  pub(crate) fn with_room(room: usize, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    Self::try_new(Body::with_room(None, room, alloc)?, alloc)
  }

  /// A node that has only a value.
  pub(crate) fn leaf(value: V, alloc: &A) -> Result<Self, NoRoom>
  where
    A: Clone,
  {
    Self::try_new(Body::with_room(Some(value), 0, alloc)?, alloc)
  }

  /// A copy with this value and this change. It has exactly the room that it
  /// needs, and it shares the children.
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
    let edges = &self.body().edges;
    let (before, new, behind) = match change {
      Change::None => (&edges[..], None, &edges[edges.len()..]),
      Change::Cut(i) => (&edges[..i], None, &edges[i + 1..]),
      Change::Put(i, edge) => (&edges[..i], Some(edge.edge), &edges[i + 1..]),
      Change::Add(at, edge) => (&edges[..at], Some(edge.edge), &edges[at..]),
    };
    let room = before.len() + usize::from(new.is_some()) + behind.len();
    let mut copy = Body::with_room(value, room, alloc)?;
    copy.push_copies(before)?;
    copy.edges.extend(new);
    copy.push_copies(behind)?;
    copy.build_index()?;
    Self::try_new(copy, alloc)
  }

  /// Makes room for `more` components behind the label of edge `i`.
  pub(crate) fn reserve_label(&mut self, i: usize, more: usize) -> Result<(), NoRoom> {
    self.body_mut().edges[i].label.reserve(more)
  }

  /// Puts an edge at index `at`.
  pub(crate) fn insert_edge(&mut self, at: usize, edge: Loose<'_, P, C, V, A>) -> Result<(), NoRoom>
  where
    C: Clone,
    A: Clone,
  {
    let body = self.body_mut();
    assert!(at <= body.edges.len());
    let index = body.plan_index(at, &edge.label()[0])?;
    reserve(&mut body.edges, 1)?;

    // From here on it only moves.
    body.edges.insert(at, edge.edge);
    match index {
      IndexChange::None => {}
      IndexChange::Build(firsts) => body.firsts = Some(firsts),
      IndexChange::Add(first) => {
        if let Some(firsts) = &mut body.firsts {
          firsts.insert(at, first);
        }
      }
    }
    Ok(())
  }

  /// Puts a new node into edge `i`, after `n` components. That node gets `value`,
  /// or a leaf with `value` behind `rest`. Both halves of the label are moved.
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
    let edge = &mut self.body_mut().edges[i];
    let Middle { link, new } = Middle::new(edge, n, rest, value, alloc)?;
    let tail = edge.label.split_off(n)?;

    // From here on it only moves.
    let child = mem::replace(&mut edge.child, link);
    new.fill(&mut edge.child, tail, child);
    Ok(())
  }

  // ---- What only moves.

  #[inline]
  pub(crate) fn child_mut(&mut self, i: usize) -> &mut Self {
    &mut self.body_mut().edges[i].child
  }

  #[inline]
  pub(crate) fn replace_value(&mut self, value: Option<V>) -> Option<V> {
    mem::replace(&mut self.body_mut().value, value)
  }

  /// Moves edge `i` out. Its room stays.
  pub(crate) fn take_edge<'a>(&mut self, i: usize, _: &'a A) -> Loose<'a, P, C, V, A> {
    let body = self.body_mut();
    let mut taken = Loose::of(body.edges.remove(i));
    if !Body::<P, C, V, A>::has_index(body.edges.len()) {
      taken.index = body.firsts.take();
    } else if let Some(firsts) = &mut body.firsts {
      firsts.remove(i);
    }
    taken
  }

  /// Edge `i` takes over the components and the child of `low`, for which
  /// [`reserve_label`](Self::reserve_label) has made the room. Gives back what is
  /// left: an empty label, and the old child.
  pub(crate) fn join_edge<'a>(
    &mut self,
    i: usize,
    mut low: Loose<'a, P, C, V, A>,
  ) -> Loose<'a, P, C, V, A> {
    let edge = &mut self.body_mut().edges[i];
    edge.label.append(&mut low.edge.label);
    mem::swap(&mut edge.child, &mut low.edge.child);
    low
  }

  /// Takes all edges out, and the index. They go with what this gives back, and the
  /// node has none from the moment on when the first one is dropped.
  pub(crate) fn clear_edges(&mut self) -> Cleared<'_, P, C, V, A> {
    let body = self.body_mut();
    Cleared {
      index: body.firsts.take(),
      edges: &mut body.edges,
    }
  }
}

/// The edges of a node, which loses them when this is dropped.
pub(crate) struct Cleared<'t, P, C, V, A>
where
  P: Counter,
  A: Allocator,
{
  edges: &'t mut Vec<Edge<P, C, V, A>, A>,
  #[allow(dead_code, reason = "it is there for its drop")]
  index: Option<Vec<C, A>>,
}

impl<P: Counter, C, V, A: Allocator> Drop for Cleared<'_, P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    // The length is 0 before the first edge is dropped.
    self.edges.clear();
  }
}
