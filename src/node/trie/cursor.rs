//! Cursors over the entries of a trie, from both ends.
//!
//! An end stands at a path of nodes and next edges, one for each level, and has the key
//! of the entry that it has given last. The two ends know nothing of each other but one
//! thing: every value has an address of its own, in an edge or in a node, and does not
//! move while the trie is borrowed. So an end stops at the value that the other one has
//! given last. In the same way it stops at the first value outside of a range. No key is
//! compared on the way.
//!
//! The memory of a cursor does not come from the trie, whose allocator can be full.

use core::{alloc::Allocator, ops::Bound, ptr};
use std::vec::Vec;

use super::{
  super::{
    block::{Edge, Node, Target},
    count::Counter,
    room::{NoRoom, or_abort, reserve, reuse},
  },
  Root,
  walk::{Off, Step, Walk, find},
};
use crate::{
  Component,
  scratch::{self, Memory},
};

/// Remaining sibling edges and their parent key length during `Cursor::fold`.
type FoldEntry<'a, P, C, V, A> = (&'a [Edge<P, C, V, A>], usize);

/// A node on the way to the place of an end.
struct Frame<'a, P: Counter, C, V, A: Allocator> {
  node: Node<'a, P, C, V, A>,
  /// Those of the node, so that a step does not have to look for them.
  edges: &'a [Edge<P, C, V, A>],
  /// The edges before this one lie before the end, the others behind it.
  next: usize,
  /// The length of the key of the node.
  key_len: usize,
}

impl<'a, P: Counter, C, V, A: Allocator> Frame<'a, P, C, V, A> {
  #[inline]
  fn new(node: Node<'a, P, C, V, A>, next: usize, key_len: usize) -> Self {
    Self {
      node,
      edges: node.edges(),
      next,
      key_len,
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Clone for Frame<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Frame<'_, P, C, V, A> {}

/// One end of a cursor. Without `KEYS` the key stays empty.
struct End<'a, P: Counter, C, V, A: Allocator, B: Allocator, const KEYS: bool> {
  stack: Vec<Frame<'a, P, C, V, A>, B>,
  key: Vec<C, B>,
}

impl<P, C, V, A, B, const KEYS: bool> Clone for End<'_, P, C, V, A, B, KEYS>
where
  P: Counter,
  C: Clone,
  A: Allocator,
  B: Allocator + Clone,
{
  fn clone(&self) -> Self {
    Self {
      stack: self.stack.clone(),
      key: self.key.clone(),
    }
  }
}

impl<'a, P, C, V, A, B, const KEYS: bool> End<'a, P, C, V, A, B, KEYS>
where
  P: Counter,
  C: Component,
  A: Allocator,
  B: Allocator,
{
  /// Makes `label` the end of a key that begins with `key_len` components of the key at
  /// hand. Gives back the new length. If this fails, those components are still there.
  #[inline]
  fn extend_key(&mut self, key_len: usize, label: &[C]) -> Result<usize, NoRoom> {
    if !KEYS {
      return Ok(0);
    }
    self.key.truncate(key_len);
    reserve(&mut self.key, label.len())?;
    self.key.extend_from_slice(label);
    Ok(self.key.len())
  }

  #[inline]
  fn push(&mut self, node: Node<'a, P, C, V, A>, next: usize, key_len: usize) {
    self.stack.push(Frame::new(node, next, key_len));
  }

  /// Goes on below the last frame, where something is left for later if `keeps` says so.
  /// Then there is room for one frame more.
  #[inline]
  fn go_below(&mut self, keeps: bool, below: Frame<'a, P, C, V, A>) {
    match self.stack.last_mut() {
      Some(last) if !keeps => *last = below,
      _ => self.stack.push(below),
    }
  }

  /// The next value behind the end, which goes behind it.
  fn forward(&mut self) -> Result<Option<&'a V>, NoRoom> {
    while let Some(&Frame {
      edges,
      next,
      key_len,
      ..
    }) = self.stack.last()
    {
      let Some(edge) = edges.get(next) else {
        self.stack.pop();
        continue;
      };
      let target = edge.target();
      let below = target.with_edges();
      let keeps = next + 1 < edges.len();
      // First all that can fail, so that the next call begins here again.
      if below.is_some() && keeps {
        reserve(&mut self.stack, 1)?;
      }
      let key_len = self.extend_key(key_len, edge.label())?;
      if let Some(frame) = self.stack.last_mut() {
        frame.next += 1;
      }
      if let Some(child) = below {
        self.go_below(keeps, Frame::new(child, 0, key_len));
      }
      if let Some(value) = target.value() {
        return Ok(Some(value));
      }
    }
    Ok(None)
  }

  /// The next value before the end, which goes before it.
  fn backward(&mut self) -> Result<Option<&'a V>, NoRoom> {
    while let Some(&Frame {
      node,
      edges,
      next,
      key_len,
    }) = self.stack.last()
    {
      let Some(next) = next.checked_sub(1) else {
        // Behind all that is below the node comes its own value.
        self.stack.pop();
        if let Some(value) = node.value() {
          self.key.truncate(key_len);
          return Ok(Some(value));
        }
        continue;
      };
      let edge = &edges[next];
      let target = edge.target();
      let below = target.with_edges();
      let keeps = next > 0 || node.value().is_some();
      if below.is_some() && keeps {
        reserve(&mut self.stack, 1)?;
      }
      let key_len = self.extend_key(key_len, edge.label())?;
      if let Some(frame) = self.stack.last_mut() {
        frame.next = next;
      }
      if let Some(child) = below {
        self.go_below(keeps, Frame::new(child, child.len(), key_len));
      } else if let Some(value) = target.value() {
        return Ok(Some(value));
      }
    }
    Ok(None)
  }

  /// Puts the end at a key, below `top`. The value of this very key lies before it if
  /// `is_behind` says so, else behind it. An end without frames lies before everything.
  ///
  /// In all frames but the last one `next` is the edge that the way takes. The values of
  /// all nodes with a frame lie before the end.
  fn put_at(
    &mut self,
    top: Node<'a, P, C, V, A>,
    mut key: impl Walk<C>,
    is_behind: bool,
  ) -> Result<(), NoRoom> {
    let (mut node, mut key_len) = (top, 0);
    loop {
      let next = match find(node, &mut key) {
        Step::Down(i) => {
          reserve(&mut self.stack, 1)?;
          self.push(node, i, key_len);
          key_len = self.extend_key(key_len, node.edges()[i].label())?;
          node = node.child(i);
          continue;
        }
        Step::End if is_behind => 0,
        // Before the node: that is before its edge, where the last frame stands.
        Step::End => return Ok(()),
        Step::Leaf(i) => i + usize::from(is_behind),
        Step::Off(Off::Below(i)) => i + 1,
        // All that the edge leads to has a longer key.
        Step::Off(Off::New(i) | Off::Inside(i, _)) => i,
        Step::Off(Off::Split(i, n)) => i + usize::from(!key.is_before(&node.edges()[i].label()[n])),
      };
      reserve(&mut self.stack, 1)?;
      self.push(node, next, key_len);
      return Ok(());
    }
  }

  /// The first value behind the end, which is as [`put_at`](Self::put_at) has left it.
  fn first_behind(&self) -> Option<&'a V> {
    let mut frames = self.stack.iter().rev();
    let last = frames.next()?;
    let below = last.edges.get(last.next);
    let edge = below.or_else(|| {
      // The way goes into this edge, so what comes next is behind it.
      frames.find_map(|frame| frame.edges.get(frame.next + 1))
    })?;
    first(edge.target())
  }

  /// The last value before the end, which is as [`put_at`](Self::put_at) has left it.
  fn last_before(&self) -> Option<&'a V> {
    let mut frames = self.stack.iter().rev();
    frames.find_map(|frame| match frame.next.checked_sub(1) {
      Some(i) => last(frame.edges[i].target()),
      None => frame.node.value(),
    })
  }

  /// Whether this end lies behind the other one, and not at the same place. Both are as
  /// [`put_at`](Self::put_at) has left them.
  fn is_behind(&self, other: &Self) -> bool {
    let (a, b) = (&self.stack, &other.stack);
    let different = a.iter().zip(b).position(|(a, b)| a.next != b.next);
    if let Some(i) = different {
      return a[i].next > b[i].next;
    }
    // One of them goes on into an edge before which the other one stands.
    a.len() > b.len()
  }
}

/// The first value of all that begins here.
pub(super) fn first<'a, P: Counter, C, V, A: Allocator>(
  mut target: Target<'a, P, C, V, A>,
) -> Option<&'a V> {
  while let Target::Node(node) = target
    && node.value().is_none()
  {
    target = node.edges().first()?.target();
  }
  target.value()
}

/// The last value of all that begins here.
pub(super) fn last<'a, P: Counter, C, V, A: Allocator>(
  mut target: Target<'a, P, C, V, A>,
) -> Option<&'a V> {
  while let Target::Node(node) = target
    && let Some(edge) = node.edges().last()
  {
    target = edge.target();
  }
  target.value()
}

/// Whether it is this very value, and not only an equal one.
#[inline]
fn is_same<V>(value: &V, other: Option<&V>) -> bool {
  other.is_some_and(|other| ptr::eq(value, other))
}

/// A cursor. It gives entries from the front and from the back until the two meet.
///
/// If a function fails, nothing has happened: the next call gives what this one could
/// not.
pub(crate) struct Cursor<'a, P: Counter, C, V, A: Allocator, B: Allocator, const KEYS: bool> {
  front: End<'a, P, C, V, A, B, KEYS>,
  back: End<'a, P, C, V, A, B, KEYS>,
  front_start: Start<'a, P, C, V, A>,
  back_start: Start<'a, P, C, V, A>,
  /// The length of the key at the top of all that the cursor gives. As long as
  /// `back_start` needs it, `front.key` begins with it.
  top_len: usize,
  /// What the front must not give: the last value that the back has given, or the first
  /// one behind the range.
  front_stop: Option<&'a V>,
  /// What the back must not give: the last value that the front has given, or the last
  /// one before the range.
  back_stop: Option<&'a V>,
  /// No more than so many values are left. For a whole trie it is the exact number.
  left: usize,
}

/// How an end begins.
enum Start<'a, P: Counter, C, V, A: Allocator> {
  /// It has begun.
  Done,
  /// With this value, if there is one, and then with all that is below this node.
  At(Option<&'a V>, Option<Node<'a, P, C, V, A>>),
}

impl<P: Counter, C, V, A: Allocator> Clone for Start<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Start<'_, P, C, V, A> {}

impl<P, C, V, A, B, const KEYS: bool> Clone for Cursor<'_, P, C, V, A, B, KEYS>
where
  P: Counter,
  C: Clone,
  A: Allocator,
  B: Allocator + Clone,
{
  fn clone(&self) -> Self {
    Self {
      front: self.front.clone(),
      back: self.back.clone(),
      ..*self
    }
  }
}

impl<P, C, V, A, B, const KEYS: bool> Cursor<'_, P, C, V, A, B, KEYS>
where
  P: Counter,
  A: Allocator,
  B: Allocator,
{
  /// A cursor with nothing to give.
  #[inline]
  pub(crate) fn new_in(alloc: B) -> Self
  where
    B: Clone,
  {
    Self::over(scratch::new_in(&alloc))
  }

  /// A cursor with nothing to give, in the memory of an earlier one.
  #[inline]
  pub(crate) fn over(memory: Memory<C, B>) -> Self {
    let [front, back] = memory.map(|(stack, key)| End {
      stack: reuse(stack),
      key,
    });
    Self {
      front,
      back,
      front_start: Start::Done,
      back_start: Start::Done,
      top_len: 0,
      front_stop: None,
      back_stop: None,
      left: 0,
    }
  }

  /// The memory, with nothing in it.
  #[inline]
  pub(crate) fn into_memory(self) -> Memory<C, B> {
    [self.front, self.back].map(|end| (reuse(end.stack), reuse(end.key)))
  }
}

impl<'a, P, C, V, A, B, const KEYS: bool> Cursor<'a, P, C, V, A, B, KEYS>
where
  P: Counter,
  C: Component,
  A: Allocator,
  B: Allocator,
{
  /// Gives all of a trie.
  pub(crate) fn start(&mut self, trie: &'a Root<P, C, V, A>) {
    let Some(top) = trie.top() else {
      return;
    };
    self.front_start = Start::At(top.value(), Some(top));
    self.back_start = Start::At(None, Some(top));
    self.left = trie.len();
  }

  /// Gives what lies between two keys. If the lower one is the greater one, that is
  /// nothing.
  pub(crate) fn start_range(
    &mut self,
    trie: &'a Root<P, C, V, A>,
    lower: Bound<impl Walk<C>>,
    upper: Bound<impl Walk<C>>,
  ) -> Result<(), NoRoom> {
    let Some(top) = trie.top() else {
      return Ok(());
    };
    match lower {
      Bound::Unbounded => {}
      Bound::Included(key) => self.front.put_at(top, key, false)?,
      Bound::Excluded(key) => self.front.put_at(top, key, true)?,
    }
    let is_open = match upper {
      Bound::Unbounded => true,
      Bound::Included(key) => {
        self.back.put_at(top, key, true)?;
        false
      }
      Bound::Excluded(key) => {
        self.back.put_at(top, key, false)?;
        false
      }
    };
    if is_open {
      self.back_start = Start::At(None, Some(top));
    } else if self.back.stack.is_empty() || self.front.is_behind(&self.back) {
      // The upper bound lies before everything, or before the lower one.
      return Ok(());
    } else {
      self.front_stop = self.back.first_behind();
    }
    self.back_stop = self.front.last_before();
    match self.front.stack.split_last_mut() {
      None => self.front_start = Start::At(top.value(), Some(top)),
      // The way goes on in these edges, and what comes after it is behind them.
      Some((_, above)) => above.iter_mut().for_each(|frame| frame.next += 1),
    }
    self.left = trie.len();
    Ok(())
  }

  /// Gives what has keys that begin with `key`, and without `with_key` only the longer
  /// ones.
  pub(crate) fn start_prefix(
    &mut self,
    trie: &'a Root<P, C, V, A>,
    mut key: impl Walk<C>,
    with_key: bool,
  ) -> Result<(), NoRoom> {
    let Some(mut node) = trie.top() else {
      return Ok(());
    };
    let (top, with_top) = loop {
      let (i, is_inside) = match find(node, &mut key) {
        Step::End => break (Target::Node(node), with_key),
        Step::Down(i) | Step::Leaf(i) => (i, false),
        Step::Off(Off::Inside(i, _)) => (i, true),
        Step::Off(_) => return Ok(()),
      };
      let edge = &node.edges()[i];
      self.top_len = self.front.extend_key(self.top_len, edge.label())?;
      match edge.target() {
        // All that the edge leads to has a longer key.
        target if is_inside => break (target, true),
        Target::Node(child) => node = child,
        value => break (value, with_key),
      }
    };
    let (own, other) = if with_top {
      (top.value(), None)
    } else {
      (None, top.value())
    };
    match top {
      Target::Node(node) => {
        self.front_start = Start::At(own, Some(node));
        self.back_start = Start::At(None, Some(node));
        self.back_stop = other;
        self.left = trie.len();
      }
      Target::Value(_) if with_top => {
        self.front_start = Start::At(own, None);
        self.back_start = self.front_start;
        self.left = 1;
      }
      Target::Value(_) => {}
    }
    Ok(())
  }

  /// No more than so many values are left.
  #[inline]
  pub(crate) const fn left(&self) -> usize {
    self.left
  }

  /// The key of the value that [`next`](Self::next) has given last.
  #[inline]
  pub(crate) fn front_key(&self) -> &[C] {
    &self.front.key
  }

  /// The key of the value that [`next_back`](Self::next_back) has given last.
  #[inline]
  pub(crate) fn back_key(&self) -> &[C] {
    &self.back.key
  }

  /// The next value from the front.
  #[inline]
  pub(crate) fn next(&mut self) -> Result<Option<&'a V>, NoRoom> {
    if self.left == 0 {
      return Ok(None);
    }
    let value = match self.front_start {
      Start::Done => self.front.forward()?,
      Start::At(own, top) => {
        if let Some(top) = top {
          reserve(&mut self.front.stack, 1)?;
          self.front.push(top, 0, self.top_len);
        }
        self.front_start = Start::Done;
        match own {
          Some(own) => Some(own),
          None => self.front.forward()?,
        }
      }
    };
    match value {
      Some(value) if !is_same(value, self.front_stop) => {
        self.back_stop = Some(value);
        self.left -= 1;
        Ok(Some(value))
      }
      _ => {
        self.left = 0;
        Ok(None)
      }
    }
  }

  /// The next value from the back.
  #[inline]
  pub(crate) fn next_back(&mut self) -> Result<Option<&'a V>, NoRoom> {
    if self.left == 0 {
      return Ok(None);
    }
    let value = match self.back_start {
      Start::Done => self.back.backward()?,
      Start::At(own, top) => {
        if KEYS {
          self.back.extend_key(0, &self.front.key[..self.top_len])?;
        }
        if let Some(top) = top {
          reserve(&mut self.back.stack, 1)?;
          self.back.push(top, top.len(), self.top_len);
        }
        self.back_start = Start::Done;
        match own {
          Some(own) => Some(own),
          None => self.back.backward()?,
        }
      }
    };
    match value {
      Some(value) if !is_same(value, self.back_stop) => {
        self.front_stop = Some(value);
        self.left -= 1;
        Ok(Some(value))
      }
      _ => {
        self.left = 0;
        Ok(None)
      }
    }
  }

  /// Calls `f` with all that is left, from the front. This aborts if there is no room.
  ///
  /// The node where the end stands is not on the stack. A node goes there only if there is
  /// something left in it for later.
  pub(crate) fn fold<T>(self, init: T, mut f: impl FnMut(T, &[C], &'a V) -> T) -> T {
    const INLINE: usize = 8;

    #[cold]
    #[inline(never)]
    fn push_overflow<I, B: Allocator>(overflow: &mut Vec<I, &B>, item: I) {
      or_abort(reserve(overflow, 1));
      overflow.push(item);
    }

    if self.left == 0 {
      return init;
    }
    let Self {
      front: mut end,
      back,
      front_start: start,
      front_stop: stop,
      top_len,
      ..
    } = self;
    let mut acc = init;
    let (mut iter, mut at_key_len) = match start {
      Start::At(own, top) => {
        if let Some(value) = own {
          if is_same(value, stop) {
            return acc;
          }
          acc = f(acc, &end.key, value);
        }
        let Some(top) = top else {
          return acc;
        };
        (top.edges().iter(), top_len)
      }
      Start::Done => {
        let Some(frame) = end.stack.pop() else {
          return acc;
        };
        (
          frame.edges.get(frame.next..).unwrap_or(&[]).iter(),
          frame.key_len,
        )
      }
    };
    let mut inline: [FoldEntry<'a, P, C, V, A>; INLINE] = [(&[], 0); INLINE];
    let mut depth = 0usize;
    let mut overflow: Vec<FoldEntry<'a, P, C, V, A>, &B> = Vec::new_in(back.stack.allocator());
    loop {
      while let Some(edge) = iter.next() {
        let key_len = or_abort(end.extend_key(at_key_len, edge.label()));
        let target = edge.target();
        if let Some(value) = target.value() {
          if is_same(value, stop) {
            return acc;
          }
          acc = f(acc, &end.key, value);
        }
        if let Some(child) = target.with_edges() {
          let tail = iter.as_slice();
          if !tail.is_empty() {
            if let Some(slot) = inline.get_mut(depth) {
              *slot = (tail, at_key_len);
            } else {
              push_overflow(&mut overflow, (tail, at_key_len));
            }
            depth += 1;
          }
          iter = child.edges().iter();
          at_key_len = key_len;
        }
      }
      if let Some(next_depth) = depth.checked_sub(1) {
        depth = next_depth;
        let (edges, key_len) = if let Some(&entry) = inline.get(next_depth) {
          entry
        } else {
          overflow.pop().expect("depth tracks overflow entries")
        };
        iter = edges.iter();
        at_key_len = key_len;
      } else if let Some(frame) = end.stack.pop() {
        iter = frame.edges.get(frame.next..).unwrap_or(&[]).iter();
        at_key_len = frame.key_len;
      } else {
        return acc;
      }
    }
  }

  /// Calls `f` with all that is left, from the back. This aborts if there is no room.
  pub(crate) fn rfold<T>(mut self, init: T, mut f: impl FnMut(T, &[C], &'a V) -> T) -> T {
    let Some(value) = or_abort(self.next_back()) else {
      return init;
    };
    let Self {
      back: mut end,
      back_stop: stop,
      ..
    } = self;
    let mut acc = f(init, &end.key, value);
    while let Some(mut at) = end.stack.pop() {
      while let Some(next) = at.next.checked_sub(1) {
        at.next = next;
        let edge = &at.edges[next];
        let key_len = or_abort(end.extend_key(at.key_len, edge.label()));
        let target = edge.target();
        if let Some(child) = target.with_edges() {
          if next > 0 || at.node.value().is_some() {
            or_abort(reserve(&mut end.stack, 1));
            end.stack.push(at);
          }
          at = Frame::new(child, child.len(), key_len);
        } else if let Some(value) = target.value() {
          if is_same(value, stop) {
            return acc;
          }
          acc = f(acc, &end.key, value);
        }
      }
      // Behind all that is below the node comes its own value.
      if let Some(value) = at.node.value() {
        if is_same(value, stop) {
          return acc;
        }
        end.key.truncate(at.key_len);
        acc = f(acc, &end.key, value);
      }
    }
    acc
  }
}
