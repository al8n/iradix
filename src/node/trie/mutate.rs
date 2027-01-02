//! Edits.
//!
//! A node is *ours* if this trie has the only link to it and all nodes above it are
//! ours. Such a node changes in place. Every other node is *shared*: an edit makes
//! one copy of it, with the change already in the copy. Going down, a way is first
//! ours and then shared, never the other way round.
//!
//! Three rules give the functions their form:
//!
//! - **A node is asked once whether it is ours, and the answer holds to the end.** A
//!   shared node can turn into ours at any moment, when another thread, a clone or a
//!   destructor lets go of the last snapshot. So a second question could get another
//!   answer. Whoever was told "shared" copies. Ours never turns back.
//! - **First comes all that can fail, then only moves.** User code and the allocator
//!   run before the first change. So an edit that unwinds, or finds the allocator
//!   full, leaves the entries, the length and every snapshot as they were. The one
//!   exception is a value that `upsert_with` takes out for its closure, see there.
//! - **What leaves the trie is dropped last,** when the nodes and the length are
//!   right.
//!
//! When a value or an edge goes, exactly one node changes: that of the key (T), the
//! one above it (P) or the one above that (G). So there is nothing to repair on a way
//! back up, and no function here calls itself. A plain value in an edge counts as a T
//! without edges.
//!
//! | T has | and P | the change |
//! |---|---|---|
//! | two or more edges, or is the root | | T loses its value |
//! | one edge | | in P, the edge to T takes over T's only edge |
//! | no edge | has no value, is not the root, and keeps one edge | in G, the edge to P takes over P's other edge |
//! | no edge | has a plain value, is not the root, and keeps no edge | in G, the edge to P leads to P's value |
//! | no edge | otherwise | P loses the edge to T |

use core::{alloc::Allocator, mem};
use std::vec::Vec;

use super::{
  super::{
    block::{Change, Label, Link, Loose, Node, Room, Target},
    bytes::is_plain,
    count::Counter,
    room::{NoRoom, make_or_abort, reserve, reserve_exact},
  },
  Root,
  walk::{Off, Step, Walk, find},
};
use crate::{Component, SharedAllocator};

/// Room for the edges of a first node. A trie seldom stays at one edge.
const FIRST_ROOM: usize = 4;

/// Indexes of edges, from the first shared node downwards.
struct Path<'a, A: Allocator> {
  few: [u32; 16],
  len: usize,
  /// All of them, if there are more than fit in `few`.
  many: Vec<u32, &'a A>,
}

impl<'a, A: Allocator> Path<'a, A> {
  #[inline]
  fn new_in(alloc: &'a A) -> Self {
    Self {
      few: [0; 16],
      len: 0,
      many: Vec::new_in(alloc),
    }
  }

  #[inline]
  fn push(&mut self, i: usize) -> Result<(), NoRoom> {
    let i = u32::try_from(i).expect("a node has fewer edges");
    if let Some(slot) = self.few.get_mut(self.len) {
      *slot = i;
    } else {
      if self.many.is_empty() {
        reserve_exact(&mut self.many, 2 * self.few.len())?;
        self.many.extend_from_slice(&self.few);
      }
      reserve(&mut self.many, 1)?;
      self.many.push(i);
    }
    self.len += 1;
    Ok(())
  }

  #[inline]
  fn as_slice(&self) -> &[u32] {
    self.few.get(..self.len).unwrap_or(&self.many)
  }
}

/// The node at the end of `path`, below `node`.
#[inline]
fn node_at<'n, P: Counter, C, V, A: Allocator>(
  node: Node<'n, P, C, V, A>,
  path: &[u32],
) -> Node<'n, P, C, V, A> {
  path.iter().fold(node, |node, &i| node.child(i as usize))
}

/// What is at the end of `path`, below `node`: a node, or a value in the last edge.
#[inline]
fn follow<'n, P: Counter, C, V, A: Allocator>(
  node: Node<'n, P, C, V, A>,
  path: &[u32],
) -> Target<'n, P, C, V, A> {
  match path.split_last() {
    Some((&i, above)) => node_at(node, above).edges()[i as usize].target(),
    None => Target::Node(node),
  }
}

/// Copies the shared nodes from `link` down along `path`. `last` makes the copy of
/// the one at the end, with the change in it. The copies hang in a chain of their
/// own until all of them are there. Gives back the old link.
fn carry<P: Counter, C: Clone, V: Clone, A: SharedAllocator>(
  link: &mut Link<P, C, V, A>,
  path: &[u32],
  alloc: &A,
  last: impl FnOnce(&Link<P, C, V, A>) -> Result<Link<P, C, V, A>, NoRoom>,
) -> Result<Link<P, C, V, A>, NoRoom> {
  let mut chain = link.clone();
  let mut at = &mut chain;
  for &i in path {
    *at = at.copy(at.node().value().cloned(), Change::None, alloc)?;
    at = at.child_mut(i as usize);
  }
  *at = last(at)?;
  Ok(mem::replace(link, chain))
}

/// [`carry`] for a change of one edge: edge `i` of the node at the end of `path` leads to
/// this plain value.
fn carry_value<P: Counter, C: Clone, V: Clone, A: SharedAllocator>(
  link: &mut Link<P, C, V, A>,
  path: &[u32],
  i: usize,
  value: V,
  alloc: &A,
) -> Result<Link<P, C, V, A>, NoRoom> {
  carry(link, path, alloc, |link| {
    let node = link.node();
    let edge = Loose::to_value(&node.edges()[i], value, alloc)?;
    link.copy(node.value().cloned(), Change::Put(i, edge), alloc)
  })
}

/// A key that is not there: where it leaves the trie, and what is left of it.
enum Gap<C, A: Allocator> {
  New(usize, Label<C, A>),
  Below(usize, Label<C, A>),
  Inside(usize, usize),
  Split(usize, usize, Label<C, A>),
}

impl<C: Component, A: SharedAllocator> Gap<C, A> {
  fn new(off: Off, key: &mut impl Walk<C>, alloc: &A) -> Result<Self, NoRoom> {
    Ok(match off {
      Off::New(at) => Self::New(at, key.rest(alloc)?),
      Off::Below(i) => Self::Below(i, key.rest(alloc)?),
      Off::Inside(i, n) => Self::Inside(i, n),
      Off::Split(i, n) => Self::Split(i, n, key.rest(alloc)?),
    })
  }

  /// Puts `value` into a node of ours and counts it. Drops any leftover label last.
  fn fill<P: Counter, V>(
    self,
    link: &mut Link<P, C, V, A>,
    value: V,
    len: &mut usize,
    alloc: &A,
  ) -> Result<(), NoRoom> {
    let (i, n, rest) = match self {
      Self::New(at, rest) => {
        link.insert_edge(at, Loose::leaf(rest, value, alloc)?)?;
        *len += 1;
        return Ok(());
      }
      Self::Below(i, rest) => {
        link.split_leaf(i, rest, value, alloc)?;
        *len += 1;
        return Ok(());
      }
      Self::Inside(i, n) => (i, n, None),
      Self::Split(i, n, rest) => (i, n, Some(rest)),
    };
    fill_split(link, i, n, rest, value, len, alloc)
  }

  /// Puts `value` into a copy of `node`.
  fn change<'a, P: Counter, V>(
    self,
    node: Node<'_, P, C, V, A>,
    value: V,
    alloc: &'a A,
  ) -> Result<Change<'a, P, C, V, A>, NoRoom> {
    let (i, n, rest) = match self {
      Self::New(at, rest) => return Ok(Change::Add(at, Loose::leaf(rest, value, alloc)?)),
      Self::Below(i, rest) => {
        let edge = Loose::below(&node.edges()[i], rest, value, alloc)?;
        return Ok(Change::Put(i, edge));
      }
      Self::Inside(i, n) => (i, n, None),
      Self::Split(i, n, rest) => (i, n, Some(rest)),
    };
    let edge = Loose::middle(&node.edges()[i], n, rest, value, alloc)?;
    Ok(Change::Put(i, edge))
  }

  /// Panics if the rest of the key does not lie between its neighbours any more. A
  /// component with interior mutability can change while a closure runs.
  fn assert_order<P: Counter, V>(&self, node: Node<'_, P, C, V, A>) {
    let edges = node.edges();
    let is_right = match self {
      Self::New(at, rest) => {
        let is_behind = |i: usize| edges[i].label()[0].order(&rest[0]).is_lt();
        let is_before = |i: usize| {
          edges
            .get(i)
            .is_none_or(|edge| rest[0].order(&edge.label()[0]).is_lt())
        };
        at.checked_sub(1).is_none_or(is_behind) && is_before(*at)
      }
      Self::Below(..) | Self::Inside(..) => true,
      Self::Split(i, n, rest) => rest[0].order(&edges[*i].label()[*n]).is_ne(),
    };
    assert!(
      is_right,
      "key component ordering changed during upsert_with callback"
    );
  }
}

/// Splits an edge of a node of ours, counts the new entry, and drops any leftover label last.
fn fill_split<P: Counter, C: Component, V, A: SharedAllocator>(
  link: &mut Link<P, C, V, A>,
  i: usize,
  n: usize,
  rest: Option<Label<C, A>>,
  value: V,
  len: &mut usize,
  alloc: &A,
) -> Result<(), NoRoom> {
  let left_over = link.split_edge(i, n, rest, value, alloc)?;
  *len += 1;
  drop(left_over);
  Ok(())
}

/// The first node of a trie, for the key whose components are `rest`.
fn first_node<P: Counter, C: Clone, V, A: SharedAllocator>(
  rest: Label<C, A>,
  value: V,
  alloc: &A,
) -> Result<Link<P, C, V, A>, NoRoom> {
  if rest.is_empty() {
    return Link::leaf(value, alloc);
  }
  let mut root = Link::with_room(FIRST_ROOM, alloc)?;
  root.insert_edge(0, Loose::leaf(rest, value, alloc)?)?;
  Ok(root)
}

/// A node of ours, held through the node above it, so that the edge to it can still
/// change.
enum At<'t, P: Counter, C, V, A: Allocator> {
  Root(&'t mut Link<P, C, V, A>),
  Under(&'t mut Link<P, C, V, A>, usize),
}

/// What becomes of a node that loses an edge.
#[derive(Clone, Copy)]
enum Cut {
  Stay,
  /// It is left with one edge and no value. The edge to it takes that one over.
  Join,
  /// It is left with a plain value and no edge. The edge to it takes the value over.
  Fold,
}

impl Cut {
  /// For a node that is not the root.
  fn of<P: Counter, C, V, A: Allocator>(node: Node<'_, P, C, V, A>) -> Self {
    match (node.value(), node.len()) {
      (None, 2) => Self::Join,
      (Some(_), 1) if is_plain::<V>() => Self::Fold,
      _ => Self::Stay,
    }
  }
}

impl<'t, P: Counter, C, V, A: Allocator> At<'t, P, C, V, A> {
  #[inline]
  fn link(&mut self) -> &mut Link<P, C, V, A> {
    match self {
      Self::Root(link) => link,
      Self::Under(above, i) => above.child_mut(*i),
    }
  }

  #[inline]
  fn into_link(self) -> &'t mut Link<P, C, V, A> {
    match self {
      Self::Root(link) => link,
      Self::Under(above, i) => above.child_mut(i),
    }
  }

  /// Goes on to the node behind edge `i`, which is ours too.
  #[inline]
  fn down(self, i: usize) -> Self {
    Self::Under(self.into_link(), i)
  }

  /// What becomes of the node without edge `i`, and the room that a join needs.
  #[inline]
  fn plan_cut<'a>(&self, i: usize, alloc: &'a A) -> Result<(Cut, Room<'a, C, A>), NoRoom> {
    let Self::Under(above, to_node) = self else {
      return Ok((Cut::Stay, None));
    };
    let edge = &above.node().edges()[*to_node];
    let node = above.node().child(*to_node);
    let cut = Cut::of(node);
    let room = match cut {
      Cut::Join => edge.room_for(&node.edges()[1 - i], alloc)?,
      Cut::Stay | Cut::Fold => None,
    };
    Ok((cut, room))
  }

  /// Takes edge `i` of the node out, as [`plan_cut`](Self::plan_cut) has said, counts the
  /// removed entries, and drops what left the trie last. Only moves before the drop.
  #[inline]
  fn cut<'a>(
    self,
    i: usize,
    cut: Cut,
    room: Room<'a, C, A>,
    len: &mut usize,
    count: usize,
    alloc: &'a A,
  ) {
    match (cut, self) {
      (Cut::Join, Self::Under(above, to_node)) => {
        let low = above.child_mut(to_node).take_edge(1 - i, alloc);
        let junk = above.join_edge(to_node, low, room);
        *len -= count;
        drop(junk);
      }
      (Cut::Fold, Self::Under(above, to_node)) => {
        let junk = above.fold_node(to_node, alloc);
        *len -= count;
        drop(junk);
      }
      (_, at) => {
        let junk = at.into_link().take_edge(i, alloc);
        *len -= count;
        drop(junk);
      }
    }
  }
}

/// A place in the trie to which all of the way is ours, but perhaps not the node there.
/// Instead of a node there can be a plain value in the edge.
enum Place<'t, P: Counter, C, V, A: Allocator> {
  Root(&'t mut Link<P, C, V, A>),
  Below(At<'t, P, C, V, A>, usize),
}

/// Where a key leads.
enum Spot<'t, 'a, P: Counter, C, V, A: Allocator> {
  /// To this place.
  Here(Place<'t, P, C, V, A>),
  /// It leaves the trie at this node of ours.
  Off(At<'t, P, C, V, A>, Off),
  /// Along this path below the shared node at this place, and there to its end, or off
  /// the trie.
  Deep(Place<'t, P, C, V, A>, Path<'a, A>, Option<Off>),
}

/// The removal of a value, with everything made that can fail. Nothing has changed yet, so
/// it can also be dropped. The room is for the two labels that become one.
enum Plan<'a, P: Counter, C, V, A: Allocator> {
  /// The node is ours and keeps its edges.
  Stay,
  /// The node is shared and keeps its edges. This copy without the value takes its
  /// place.
  Copy(Link<P, C, V, A>),
  /// The edge to the node takes over the node's only edge, or this copy of it if the
  /// node is shared.
  Join(Option<Loose<'a, P, C, V, A>>, Room<'a, C, A>),
  /// There are no edges below the value. The edge to it goes.
  Cut(Cut, Room<'a, C, A>),
}

/// Takes the value behind edge `i`, where all is ours. A plain value in an edge is copied out.
#[inline]
fn take_edge_value<P: Counter, C, V, A: Allocator>(
  link: &mut Link<P, C, V, A>,
  i: usize,
) -> Option<V> {
  match link.node().edges()[i].target() {
    Target::Node(_) => link.child_mut(i).replace_value(None),
    leaf => leaf.copy_value(),
  }
}

impl<'t, P: Counter, C: Clone, V, A: SharedAllocator> Place<'t, P, C, V, A> {
  /// The link to the node there.
  #[inline]
  fn link(&mut self) -> &mut Link<P, C, V, A> {
    match self {
      Self::Root(link) => link,
      Self::Below(at, i) => at.link().child_mut(*i),
    }
  }

  #[inline]
  fn target(&mut self) -> Target<'_, P, C, V, A> {
    match self {
      Self::Root(link) => Target::Node(link.node()),
      Self::Below(at, i) => at.link().node().edges()[*i].target(),
    }
  }

  /// Whether what is there is ours. A value in an edge is.
  #[inline]
  fn is_ours(&mut self) -> bool {
    match self {
      Self::Root(link) => link.is_ours(),
      Self::Below(at, i) => {
        let child = at.link().node().edges()[*i].child();
        child.is_none_or(Link::is_ours)
      }
    }
  }

  /// Puts a value there, where all is ours. Gives back the old one.
  fn replace_value(&mut self, value: V) -> Option<V> {
    let (at, i) = match self {
      Self::Root(link) => return link.replace_value(Some(value)),
      Self::Below(at, i) => (at, *i),
    };
    let link = at.link();
    match link.node().edges()[i].target() {
      Target::Node(_) => link.child_mut(i).replace_value(Some(value)),
      Target::Value(_) => Some(link.replace_leaf(i, value)),
    }
  }

  /// Takes the value out, where all is ours. A plain value in an edge is copied out.
  #[inline]
  fn take_value(&mut self) -> Option<V> {
    match self {
      Self::Root(link) => link.replace_value(None),
      Self::Below(at, i) => take_edge_value(at.link(), *i),
    }
  }

  /// Removes the value here directly, counts it, and drops what left the trie last. `mine` is
  /// whether what is here is ours; `copy` is the value to return if it is shared.
  #[inline]
  fn remove_here(
    self,
    mine: bool,
    copy: Option<V>,
    len: &mut usize,
    alloc: &A,
  ) -> Result<Option<V>, NoRoom> {
    match self {
      Self::Below(mut at, i) => {
        let target_len = at.link().node().edges()[i].target().len();
        match target_len {
          0 => match at {
            At::Root(above) => {
              let value = if mine {
                take_edge_value(above, i)
              } else {
                copy
              };
              let junk = above.take_edge(i, alloc);
              *len -= 1;
              drop(junk);
              Ok(value)
            }
            At::Under(above, to_node) => match Cut::of(above.node().child(to_node)) {
              Cut::Join => {
                let up = above.node();
                let room =
                  up.edges()[to_node].room_for(&up.child(to_node).edges()[1 - i], alloc)?;
                let value = if mine {
                  take_edge_value(above.child_mut(to_node), i)
                } else {
                  copy
                };
                let low = above.child_mut(to_node).take_edge(1 - i, alloc);
                let junk = above.join_edge(to_node, low, room);
                *len -= 1;
                drop(junk);
                Ok(value)
              }
              Cut::Fold => {
                let value = if mine {
                  take_edge_value(above.child_mut(to_node), i)
                } else {
                  copy
                };
                let junk = above.fold_node(to_node, alloc);
                *len -= 1;
                drop(junk);
                Ok(value)
              }
              Cut::Stay => {
                let node = above.child_mut(to_node);
                let value = if mine { take_edge_value(node, i) } else { copy };
                let junk = node.take_edge(i, alloc);
                *len -= 1;
                drop(junk);
                Ok(value)
              }
            },
          },
          1 => {
            let above = at.into_link();
            let up = above.node();
            let low_ref = &up.child(i).edges()[0];
            let copy_edge = if mine {
              None
            } else {
              Some(Loose::copy_of(low_ref, alloc)?)
            };
            let room = up.edges()[i].room_for(low_ref, alloc)?;
            let value = if mine {
              take_edge_value(above, i)
            } else {
              copy
            };
            let low = match copy_edge {
              Some(low) => low,
              None => above.child_mut(i).take_edge(0, alloc),
            };
            let junk = above.join_edge(i, low, room);
            *len -= 1;
            drop(junk);
            Ok(value)
          }
          _ if mine => {
            let value = take_edge_value(at.into_link(), i);
            *len -= 1;
            Ok(value)
          }
          _ => {
            let link = at.into_link().child_mut(i);
            let new = link.copy(None, Change::None, alloc)?;
            let old = mem::replace(link, new);
            *len -= 1;
            drop(old);
            Ok(copy)
          }
        }
      }
      Self::Root(link) if mine => {
        let value = link.replace_value(None);
        *len -= 1;
        Ok(value)
      }
      Self::Root(link) => {
        let new = link.copy(None, Change::None, alloc)?;
        let old = mem::replace(link, new);
        *len -= 1;
        drop(old);
        Ok(copy)
      }
    }
  }

  /// Makes all that the removal of the value there needs, and changes nothing. `mine` is
  /// the answer to the question whether it is ours.
  fn plan<'a>(&mut self, mine: bool, alloc: &'a A) -> Result<Plan<'a, P, C, V, A>, NoRoom> {
    if let Self::Below(at, i) = self {
      let above = at.link().node();
      let edge = &above.edges()[*i];
      match edge.target().len() {
        0 => {
          let (cut, room) = at.plan_cut(*i, alloc)?;
          return Ok(Plan::Cut(cut, room));
        }
        1 => {
          let low = &above.child(*i).edges()[0];
          let copy = if mine {
            None
          } else {
            Some(Loose::copy_of(low, alloc)?)
          };
          let room = edge.room_for(low, alloc)?;
          return Ok(Plan::Join(copy, room));
        }
        _ => {}
      }
    }
    if mine {
      return Ok(Plan::Stay);
    }
    let copy = self.link().copy(None, Change::None, alloc)?;
    Ok(Plan::Copy(copy))
  }

  /// Finishes the removal that [`plan`](Self::plan) has prepared, counts it, and drops what
  /// left the trie last. A node that is ours has lost its value already. Only moves before
  /// the drop.
  fn commit<'a>(self, plan: Plan<'a, P, C, V, A>, len: &mut usize, alloc: &'a A) {
    match (plan, self) {
      (Plan::Stay, _) => *len -= 1,
      (Plan::Copy(copy), mut place) => {
        let old = mem::replace(place.link(), copy);
        *len -= 1;
        drop(old);
      }
      (Plan::Join(copy, room), Self::Below(at, i)) => {
        let above = at.into_link();
        let low = match copy {
          Some(low) => low,
          None => above.child_mut(i).take_edge(0, alloc),
        };
        let junk = above.join_edge(i, low, room);
        *len -= 1;
        drop(junk);
      }
      (Plan::Cut(cut, room), Self::Below(at, i)) => at.cut(i, cut, room, len, 1, alloc),
      (Plan::Join(..) | Plan::Cut(..), Self::Root(_)) => unreachable!("no edge leads to the root"),
    }
  }
}

impl<P: Counter, C: Clone, V: Clone, A: SharedAllocator> Place<'_, P, C, V, A> {
  /// Takes the value at the end of `path` out, below the shared node here, counts it, and
  /// drops what left the trie last. Everything that a snapshot has stays as it is.
  fn remove_below(mut self, path: &[u32], len: &mut usize, alloc: &A) -> Result<(), NoRoom> {
    let link = self.link();
    let edges = follow(link.node(), path).len();
    let old = match path.split_last() {
      Some((&i, above)) if edges == 0 => return self.cut_below(above, i as usize, len, 1, alloc),
      Some((&i, above)) if edges == 1 => carry(link, above, alloc, |link| {
        let (node, i) = (link.node(), i as usize);
        let low = &node.child(i).edges()[0];
        let edge = Loose::joined(&node.edges()[i], low, alloc)?;
        link.copy(node.value().cloned(), Change::Put(i, edge), alloc)
      })?,
      _ => carry(link, path, alloc, |link| {
        link.copy(None, Change::None, alloc)
      })?,
    };
    *len -= 1;
    drop(old);
    Ok(())
  }

  /// Takes edge `i` out of the node at the end of `path`, below the shared node here, counts
  /// the removed entries, and drops what left the trie last.
  fn cut_below(
    mut self,
    path: &[u32],
    i: usize,
    len: &mut usize,
    count: usize,
    alloc: &A,
  ) -> Result<(), NoRoom> {
    let node = node_at(self.link().node(), path);
    let cut = Cut::of(node);
    let old = match (cut, path.split_last(), self) {
      (Cut::Join, Some((&to_node, above)), mut place) => {
        carry(place.link(), above, alloc, |link| {
          let (node, to_node) = (link.node(), to_node as usize);
          let low = &node.child(to_node).edges()[1 - i];
          let edge = Loose::joined(&node.edges()[to_node], low, alloc)?;
          link.copy(node.value().cloned(), Change::Put(to_node, edge), alloc)
        })?
      }
      (Cut::Fold, Some((&to_node, above)), mut place) => {
        let value = node_at(place.link().node(), path).value().cloned();
        let value = value.expect("the node has a value");
        carry_value(place.link(), above, to_node as usize, value, alloc)?
      }
      // The first shared node goes. The one above it is ours and changes in place.
      (Cut::Join, None, Self::Below(at, to_node)) => {
        let above = at.into_link();
        let up = above.node();
        let low = &up.child(to_node).edges()[1 - i];
        let copy = Loose::copy_of(low, alloc)?;
        let room = up.edges()[to_node].room_for(low, alloc)?;
        let junk = above.join_edge(to_node, copy, room);
        *len -= count;
        drop(junk);
        return Ok(());
      }
      (Cut::Fold, None, Self::Below(at, to_node)) => {
        let junk = at.into_link().fold_node(to_node, alloc);
        *len -= count;
        drop(junk);
        return Ok(());
      }
      (_, _, mut place) => carry(place.link(), path, alloc, |link| {
        link.copy(link.node().value().cloned(), Change::Cut(i), alloc)
      })?,
    };
    *len -= count;
    drop(old);
    Ok(())
  }
}

/// Finds the place of a key, for an edit that can take a node out.
fn locate<'t, 'a, P: Counter, C: Component, V, A: SharedAllocator>(
  root: &'t mut Link<P, C, V, A>,
  key: &mut impl Walk<C>,
  alloc: &'a A,
) -> Result<Spot<'t, 'a, P, C, V, A>, NoRoom> {
  if key.is_done() {
    return Ok(Spot::Here(Place::Root(root)));
  }
  if !root.is_ours() {
    return read_on(Place::Root(root), key, alloc);
  }
  let mut at = At::Root(root);
  loop {
    let node = at.link().node();
    match find(node, key) {
      Step::Down(i) => {
        if key.is_done() {
          return Ok(Spot::Here(Place::Below(at, i)));
        }
        if !node.edges()[i].child().is_some_and(Link::is_ours) {
          return read_on(Place::Below(at, i), key, alloc);
        }
        at = at.down(i);
      }
      Step::Leaf(i) => return Ok(Spot::Here(Place::Below(at, i))),
      Step::Off(off) => return Ok(Spot::Off(at, off)),
      Step::End => unreachable!("a key that ends is seen from the node above"),
    }
  }
}

/// Goes on below the first shared node. Changes nothing.
fn read_on<'t, 'a, P: Counter, C: Component, V, A: SharedAllocator>(
  mut place: Place<'t, P, C, V, A>,
  key: &mut impl Walk<C>,
  alloc: &'a A,
) -> Result<Spot<'t, 'a, P, C, V, A>, NoRoom> {
  let mut path = Path::new_in(alloc);
  let mut node = place.link().node();
  let off = loop {
    match find(node, key) {
      Step::Down(i) => {
        path.push(i)?;
        node = node.child(i);
      }
      Step::Leaf(i) => {
        path.push(i)?;
        break None;
      }
      Step::End => break None,
      Step::Off(off) => break Some(off),
    }
  };
  Ok(Spot::Deep(place, path, off))
}

/// An edit that can empty the trie. A trie without entries has no root node,
/// however the edit ends.
struct Edit<'r, P: Counter, C, V, A: Allocator>(&'r mut Root<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Edit<'_, P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    if self.0.len == 0 {
      self.0.root = None;
    }
  }
}

/// A value of ours in the hands of the closure of `upsert_with`. The entry goes
/// with this, unless the closure has given a value back.
struct Lent<'l, 't, 'a, P: Counter, C: Clone, V, A: SharedAllocator> {
  /// The place that the value has come from. `None`: there is a value again.
  place: Option<Place<'t, P, C, V, A>>,
  /// The removal, if it was planned before the closure.
  plan: Option<Plan<'a, P, C, V, A>>,
  len: &'l mut usize,
  alloc: &'a A,
}

impl<P: Counter, C: Clone, V, A: SharedAllocator> Drop for Lent<'_, '_, '_, P, C, V, A> {
  fn drop(&mut self) {
    if let Some(mut place) = self.place.take() {
      let plan = match self.plan.take() {
        Some(plan) => plan,
        // The entry cannot stay without its value.
        None => make_or_abort(|| place.plan(true, self.alloc)),
      };
      place.commit(plan, self.len, self.alloc);
    }
  }
}

/// The entries that a bulk removal takes: all below a place, and perhaps the one there.
struct Doomed<'n, P: Counter, C, V, A: Allocator> {
  top: Target<'n, P, C, V, A>,
  with_top: bool,
}

impl<'n, P: Counter, C, V, A: Allocator> Doomed<'n, P, C, V, A> {
  /// Calls `each` with every value, in the order of the keys.
  fn visit(&self, mut each: impl FnMut(&'n V)) -> Result<(), NoRoom> {
    if self.with_top
      && let Some(value) = self.top.value()
    {
      each(value);
    }
    match self.top {
      Target::Node(node) => node.values_below(each),
      Target::Value(_) => Ok(()),
    }
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  C: Component,
  V: Clone,
  P: Counter,
  A: SharedAllocator,
{
  /// Puts `value` at `key`, and gives back the value that was there. Of the key only
  /// the components are cloned that are stored.
  pub(crate) fn insert(&mut self, mut key: impl Walk<C>, value: V) -> Result<Option<V>, NoRoom> {
    let alloc = &self.alloc;
    let Some(mut link) = self.root.as_mut() else {
      let rest = key.rest(alloc)?;
      self.root = Some(first_node(rest, value, alloc)?);
      self.len = 1;
      return Ok(None);
    };
    while link.is_ours() {
      match find(link.node(), &mut key) {
        Step::Down(i) => link = link.child_mut(i),
        Step::Leaf(i) => return Ok(Some(link.replace_leaf(i, value))),
        Step::End => {
          let old = link.replace_value(Some(value));
          self.len += usize::from(old.is_none());
          return Ok(old);
        }
        Step::Off(off) => {
          match off {
            Off::New(at) => {
              let rest = key.rest(alloc)?;
              link.insert_edge(at, Loose::leaf(rest, value, alloc)?)?;
              self.len += 1;
            }
            Off::Below(i) => {
              let rest = key.rest(alloc)?;
              link.split_leaf(i, rest, value, alloc)?;
              self.len += 1;
            }
            Off::Inside(i, n) => fill_split(link, i, n, None, value, &mut self.len, alloc)?,
            Off::Split(i, n) => {
              let rest = key.rest(alloc)?;
              fill_split(link, i, n, Some(rest), value, &mut self.len, alloc)?;
            }
          }
          return Ok(None);
        }
      }
    }

    // `link` is the first shared node.
    let mut path = Path::new_in(alloc);
    let mut node = link.node();
    let (old, new, change) = loop {
      match find(node, &mut key) {
        Step::Down(i) => {
          path.push(i)?;
          node = node.child(i);
        }
        Step::Leaf(i) => {
          let edge = &node.edges()[i];
          let change = Change::Put(i, Loose::to_value(edge, value, alloc)?);
          break (edge.target().value().cloned(), None, change);
        }
        Step::End => break (node.value().cloned(), Some(value), Change::None),
        Step::Off(off) => {
          let gap = Gap::new(off, &mut key, alloc)?;
          break (None, None, gap.change(node, value, alloc)?);
        }
      }
    };
    let junk = carry(link, path.as_slice(), alloc, |link| {
      let value = new.or_else(|| link.node().value().cloned());
      link.copy(value, change, alloc)
    })?;
    self.len += usize::from(old.is_none());
    drop(junk);
    Ok(old)
  }

  /// Takes the value at `key` out. If a snapshot keeps it, `copy` makes what the
  /// caller gets. `None` says that there is no such entry; nothing is copied then.
  fn take(
    &mut self,
    mut key: impl Walk<C>,
    copy: impl FnOnce(&V) -> Option<V>,
  ) -> Result<Option<Option<V>>, NoRoom> {
    let edit = Edit(self);
    let Root { root, len, alloc } = &mut *edit.0;
    let alloc = &*alloc;
    let Some(top) = root.as_mut() else {
      return Ok(None);
    };
    match locate(top, &mut key, alloc)? {
      Spot::Here(mut place) => {
        // The one question to this node.
        let mine = place.is_ours();
        let Some(copy) = place
          .target()
          .value()
          .map(|value| if mine { None } else { copy(value) })
        else {
          return Ok(None);
        };
        if *len == 1 {
          let value = if mine { place.take_value() } else { copy };
          drop(place);
          let old = root.take();
          *len = 0;
          drop(old);
          return Ok(Some(value));
        }
        Ok(Some(place.remove_here(mine, copy, len, alloc)?))
      }
      Spot::Deep(mut place, path, None) => {
        let Some(value) = follow(place.link().node(), path.as_slice()).value() else {
          return Ok(None);
        };
        let copy = copy(value);
        if *len == 1 {
          drop(place);
          let old = root.take();
          *len = 0;
          drop((old, path));
          return Ok(Some(copy));
        }
        place.remove_below(path.as_slice(), len, alloc)?;
        // A long path has memory of its own, freed behind the length.
        drop(path);
        Ok(Some(copy))
      }
      Spot::Off(..) | Spot::Deep(..) => Ok(None),
    }
  }

  /// Takes the value at `key` out and gives it back. A value that a snapshot keeps
  /// is cloned.
  pub(crate) fn remove(&mut self, key: impl Walk<C>) -> Result<Option<V>, NoRoom> {
    let value = self.take(key, |value| Some(value.clone()))?;
    Ok(value.flatten())
  }

  /// Takes the value at `key` out, and says whether there was one. A value that a
  /// snapshot keeps is not cloned.
  pub(crate) fn delete_exact(&mut self, key: impl Walk<C>) -> Result<bool, NoRoom> {
    let value = self.take(key, |_| None)?;
    Ok(value.is_some())
  }

  /// Puts what `f` makes of the value at `key` in its place.
  ///
  /// `f` gets the value itself if its node is ours and it is not plain, else a clone.
  /// While `f` has the value itself the entry is out of the trie. To put a value back needs
  /// no room. If `f` gives none or unwinds, the entry goes, and the process ends if there
  /// is no room for that. In all other cases nothing changes if something fails.
  pub(crate) fn upsert_with<F>(&mut self, key: impl Walk<C>, f: F) -> Result<(), NoRoom>
  where
    F: FnOnce(Option<V>) -> Option<V>,
  {
    self.upsert::<false, _>(key, f)
  }

  /// [`upsert_with`](Self::upsert_with) for a caller who wants to know that there is no
  /// room. So it makes the room for a removal before `f` gets the value itself. If there is
  /// none, `f` gets a clone, and only a removal fails.
  pub(crate) fn try_upsert_with<F>(&mut self, key: impl Walk<C>, f: F) -> Result<(), NoRoom>
  where
    F: FnOnce(Option<V>) -> Option<V>,
  {
    self.upsert::<true, _>(key, f)
  }

  fn upsert<const PLANS_FIRST: bool, F>(
    &mut self,
    mut key: impl Walk<C>,
    f: F,
  ) -> Result<(), NoRoom>
  where
    F: FnOnce(Option<V>) -> Option<V>,
  {
    let edit = Edit(self);
    let Root { root, len, alloc } = &mut *edit.0;
    let alloc = &*alloc;
    let Some(top) = root.as_mut() else {
      // The key is read before `f` runs, as in a trie with entries.
      let rest = key.rest(alloc)?;
      if let Some(value) = f(None) {
        *root = Some(first_node(rest, value, alloc)?);
        *len = 1;
      }
      return Ok(());
    };
    match locate(top, &mut key, alloc)? {
      Spot::Here(mut place) => {
        // The one question to this node.
        let mine = place.is_ours();
        let was_there = place.target().value().is_some();
        if mine && was_there && !is_plain::<V>() {
          let plan = if PLANS_FIRST {
            place.plan(mine, alloc).map(Some)
          } else {
            Ok(None)
          };
          if let Ok(plan) = plan {
            lend(place, plan, len, f, alloc);
            return Ok(());
          }
          // Without room for a removal `f` gets a clone. What it gives back needs none.
        }
        match f(place.target().value().cloned()) {
          Some(value) if mine => {
            let old = place.replace_value(value);
            *len += usize::from(!was_there);
            drop(old);
          }
          Some(value) => {
            let link = place.link();
            let copy = link.copy(Some(value), Change::None, alloc)?;
            let old = mem::replace(link, copy);
            *len += usize::from(!was_there);
            drop(old);
          }
          None if was_there => {
            if *len == 1 {
              drop(place);
              let old = root.take();
              *len = 0;
              drop(old);
              return Ok(());
            }
            let old = place.remove_here(mine, None, len, alloc)?;
            drop(old);
          }
          None => {}
        }
      }
      Spot::Off(mut at, off) => {
        let gap = Gap::new(off, &mut key, alloc)?;
        if let Some(value) = f(None) {
          let link = at.link();
          gap.assert_order(link.node());
          gap.fill(link, value, len, alloc)?;
        }
      }
      Spot::Deep(mut place, path, None) => {
        let target = follow(place.link().node(), path.as_slice());
        let was_there = target.value().is_some();
        let is_leaf = matches!(target, Target::Value(_));
        match f(target.value().cloned()) {
          Some(value) => {
            let old = match path.as_slice().split_last() {
              Some((&i, above)) if is_leaf => {
                carry_value(place.link(), above, i as usize, value, alloc)?
              }
              _ => carry(place.link(), path.as_slice(), alloc, |link| {
                link.copy(Some(value), Change::None, alloc)
              })?,
            };
            *len += usize::from(!was_there);
            drop((old, path));
          }
          None if was_there => {
            if *len == 1 {
              drop(place);
              let old = root.take();
              *len = 0;
              drop((old, path));
              return Ok(());
            }
            place.remove_below(path.as_slice(), len, alloc)?;
            drop(path);
          }
          None => {}
        }
      }
      Spot::Deep(mut place, path, Some(off)) => {
        let gap = Gap::new(off, &mut key, alloc)?;
        if let Some(value) = f(None) {
          let node = node_at(place.link().node(), path.as_slice());
          gap.assert_order(node);
          let change = gap.change(node, value, alloc)?;
          let old = carry(place.link(), path.as_slice(), alloc, |link| {
            link.copy(link.node().value().cloned(), change, alloc)
          })?;
          *len += 1;
          drop(old);
        }
      }
    }
    Ok(())
  }

  /// Takes out all entries whose keys begin with `key`, without `with_key` only the
  /// longer ones. `each` sees them before anything has changed. Gives back their
  /// number.
  fn unlink(
    &mut self,
    mut key: impl Walk<C>,
    with_key: bool,
    each: impl FnOnce(Doomed<'_, P, C, V, A>, usize) -> Result<(), NoRoom>,
  ) -> Result<usize, NoRoom> {
    let edit = Edit(self);
    let Root { root, len, alloc } = &mut *edit.0;
    let alloc = &*alloc;
    let Some(top) = root.as_mut() else {
      return Ok(0);
    };
    // As in `take`, a long path is freed last.
    let mut spot = locate(top, &mut key, alloc)?;

    // The top of what goes, and whether its value stays.
    let (top, keeps) = match &mut spot {
      Spot::Here(place) => {
        let top = place.target();
        (top, !with_key && top.value().is_some())
      }
      Spot::Off(at, Off::Inside(i, _)) => (at.link().node().edges()[*i].target(), false),
      Spot::Deep(place, path, None) => {
        let top = follow(place.link().node(), path.as_slice());
        (top, !with_key && top.value().is_some())
      }
      Spot::Deep(place, path, Some(Off::Inside(i, _))) => {
        let node = node_at(place.link().node(), path.as_slice());
        (node.edges()[*i].target(), false)
      }
      Spot::Off(..) | Spot::Deep(..) => return Ok(0),
    };
    let doomed = Doomed {
      top,
      with_top: !keeps,
    };
    let mut count = 0;
    doomed.visit(|_| count += 1)?;
    if count == 0 {
      return Ok(0);
    }
    each(doomed, count)?;

    if count == *len {
      // It borrows the root.
      drop(spot);
      let old = root.take();
      *len = 0;
      drop(old);
      return Ok(count);
    }
    match spot {
      // A plain value that stays comes into the edge.
      Spot::Here(Place::Below(at, i)) if keeps && is_plain::<V>() => {
        let junk = at.into_link().fold_node(i, alloc);
        *len -= count;
        drop(junk);
      }
      Spot::Deep(mut place, ref path, None) if keeps && is_plain::<V>() => {
        let path = path.as_slice();
        let value = follow(place.link().node(), path).value().cloned();
        let value = value.expect("it stays");
        let (&i, above) = path.split_last().expect("the key goes on");
        let old = carry_value(place.link(), above, i as usize, value, alloc)?;
        *len -= count;
        drop(old);
      }
      Spot::Here(mut place) if keeps => {
        let link = place.link();
        if link.is_ours() {
          let edges = link.clear_edges();
          *len -= count;
          drop(edges);
          return Ok(count);
        }
        let bare = bare_copy(link, alloc)?;
        let old = mem::replace(link, bare);
        *len -= count;
        drop(old);
      }
      Spot::Deep(mut place, ref path, None) if keeps => {
        let old = carry(place.link(), path.as_slice(), alloc, |link| {
          bare_copy(link, alloc)
        })?;
        *len -= count;
        drop(old);
      }
      Spot::Here(Place::Below(at, i)) | Spot::Off(at, Off::Inside(i, _)) => {
        let (cut, room) = at.plan_cut(i, alloc)?;
        at.cut(i, cut, room, len, count, alloc);
      }
      Spot::Deep(place, ref path, Some(Off::Inside(i, _))) => {
        place.cut_below(path.as_slice(), i, len, count, alloc)?;
      }
      Spot::Deep(place, ref path, None) => {
        let (&i, above) = path.as_slice().split_last().expect("the key goes on");
        place.cut_below(above, i as usize, len, count, alloc)?;
      }
      Spot::Here(Place::Root(_)) | Spot::Off(..) | Spot::Deep(..) => {
        unreachable!("the whole trie, or nothing")
      }
    }
    Ok(count)
  }

  /// Takes out the entries below `key`, not that at `key` itself. Gives back their
  /// number.
  pub(crate) fn remove_descendants(&mut self, key: impl Walk<C>) -> Result<usize, NoRoom> {
    self.unlink(key, false, |_, _| Ok(()))
  }

  /// Takes out all entries whose keys begin with `key`. Gives back their number.
  pub(crate) fn delete_prefix(&mut self, key: impl Walk<C>) -> Result<usize, NoRoom> {
    self.unlink(key, true, |_, _| Ok(()))
  }

  /// [`remove_descendants`](Self::remove_descendants), with clones of the values.
  pub(crate) fn drain_descendants(&mut self, key: impl Walk<C>) -> Result<Vec<V, A>, NoRoom> {
    self.drain(key, false)
  }

  /// [`delete_prefix`](Self::delete_prefix), with clones of the values.
  pub(crate) fn drain_prefix(&mut self, key: impl Walk<C>) -> Result<Vec<V, A>, NoRoom> {
    self.drain(key, true)
  }

  fn drain(&mut self, key: impl Walk<C>, with_key: bool) -> Result<Vec<V, A>, NoRoom> {
    let mut out = Vec::new_in(self.alloc.clone());
    self.unlink(key, with_key, |doomed, count| {
      reserve_exact(&mut out, count)?;
      doomed.visit(|value| out.push(value.clone()))
    })?;
    Ok(out)
  }
}

/// A copy of a node that keeps its value and loses its edges.
fn bare_copy<P: Counter, C, V: Clone, A: SharedAllocator>(
  link: &Link<P, C, V, A>,
  alloc: &A,
) -> Result<Link<P, C, V, A>, NoRoom> {
  let mut bare = Link::with_room(0, alloc)?;
  bare.replace_value(link.node().value().cloned());
  Ok(bare)
}

/// Gives the value of a node of ours to `f`, and puts back what `f` makes of it.
fn lend<'a, P: Counter, C: Clone, V, A: SharedAllocator>(
  mut place: Place<'_, P, C, V, A>,
  plan: Option<Plan<'a, P, C, V, A>>,
  len: &mut usize,
  f: impl FnOnce(Option<V>) -> Option<V>,
  alloc: &'a A,
) {
  let value = place.take_value();
  let mut lent = Lent {
    place: Some(place),
    plan,
    len,
    alloc,
  };
  if let Some(value) = f(value)
    && let Some(mut place) = lent.place.take()
  {
    place.replace_value(value);
  }
}
