//! A node in one block of memory, and the links to it.
//!
//! All unsafe code of the trie is here, in `label.rs` and in `bytes.rs`, but for one
//! function of `room.rs`.
//!
//! # A block
//!
//! | part | |
//! |---|---|
//! | the word | the number of links; when the last one has gone, the next block in the list of [`Rest`] |
//! | `len`, `room` | the edges there are, and the edges there is room for; the top bit of `room` says that there is a value |
//! | the allocator | |
//! | the value | here if it is small, else at the end. The place is there in every block, the value perhaps not |
//! | first components | bytes: a list of 16 for up to 16 edges, a table of 256 for more. Other types without a destructor: a list with one for each edge. Else none: a search looks at the labels |
//! | edges | |
//!
//! A table says for each byte how many edges begin with a smaller one. So it is the
//! index of the edge that begins with this byte, or of the place where such an edge
//! belongs.
//!
//! # What always holds
//!
//! The unsafe code rests on these points and on nothing else. In particular not on
//! the order of the edges, nor on their first components being different or the same
//! as those beside them: they come from a user type, which can lie.
//!
//! - **I1.** The room of a block never changes. Its size and all places in it are
//!   functions of the room and the types. It is freed with the layout that it was
//!   allocated with.
//! - **I2.** `len <= room`. The edges below `len` are initialized, each with one
//!   component at least. Nothing behind them is read.
//! - **I3.** In a block with room for edges, a list or table of bytes is initialized
//!   as a whole, and a list of other components below `len`. A block without room has
//!   none, and no place for edges, and nobody looks for them.
//! - **I4.** The value is there exactly if its bit is set. An edge leads to a value, and
//!   not to a node, exactly if its label is marked. That happens only if `V` is one of
//!   the plain types, and those are always there.
//! - **I5.** All allocators of a trie are clones of one [`SharedAllocator`]: that is what
//!   [`Link::with_room`] asks for, and no node comes from anywhere else. So each of them can
//!   free what another one has given, and a label stays valid while the block of its node
//!   has one. Where a function takes an allocator, `trie/` gives it that of its `Root`.
//! - **I6.** A block is changed only through a `&mut Link` that is the only link to it,
//!   and all functions that do so assert it. They also check every index and length
//!   that they are given.
//! - **I7.** All of this holds whenever foreign code can run: `Clone` and `Ord` of a
//!   component, destructors, and all functions of the allocator. What is not in a node
//!   then belongs to a guard: a [`Label`], a [`Loose`] or a [`Link`].

use core::{
  alloc::{Allocator, Layout},
  cmp::Ordering,
  marker::PhantomData,
  mem::{self, ManuallyDrop, MaybeUninit},
  ptr::{self, NonNull},
  slice,
};

#[cfg(all(test, loom))]
use loom::cell::UnsafeCell;

pub(super) use super::label::Label;
use super::{
  bytes::{self, LIST, byte, copy_plain, is_byte, is_plain},
  count::{ArcKind, Counter},
  label::Parts,
  room::NoRoom,
};
use crate::{Component, RadixKey, SharedAllocator};

#[cfg(test)]
mod tests;

/// The most edges of a node.
const MOST: usize = (1 << 31) - 1;

/// The most edges of a node of bytes: one for each byte.
const BYTES: usize = 256;

const HAS_VALUE: u32 = 1 << 31;

// ------------------------------------------------------------------------- edges

/// The way from a node to what is below it: another node, or a plain value, which lies
/// in the edge itself.
///
/// It has no allocator, so it cannot free itself: in hand it is a [`Loose`].
#[repr(C)]
pub(crate) struct Edge<P: Counter, C, V, A: Allocator> {
  parts: Parts<C>,
  end: RawEnd<P, C, V, A>,
}

/// See I4.
#[repr(C)]
union RawEnd<P: Counter, C, V, A: Allocator> {
  node: ManuallyDrop<Link<P, C, V, A>>,
  value: Bits,
}

/// The place of a plain value. A copy of it is a clone of the value.
type Bits = MaybeUninit<u64>;

/// The bits of a plain value.
#[inline]
fn to_bits<V>(value: V) -> Bits {
  assert!(is_plain::<V>());
  let mut bits = Bits::uninit();
  // SAFETY: A plain value has no more than the size and the alignment of a `u64`.
  unsafe { bits.as_mut_ptr().cast::<V>().write(value) };
  bits
}

/// The value with these bits.
///
/// # Safety
///
/// They are those of a plain `V`.
#[inline]
unsafe fn from_bits<V>(bits: Bits) -> V {
  // SAFETY: By the contract.
  unsafe { bits.as_ptr().cast::<V>().read() }
}

/// What an edge leads to, to read.
pub(crate) enum Target<'a, P: Counter, C, V, A: Allocator> {
  Node(Node<'a, P, C, V, A>),
  Value(&'a V),
}

/// What an edge leads to, in hand.
enum End<P: Counter, C, V, A: Allocator> {
  Node(Link<P, C, V, A>),
  /// See I4.
  Value(Bits),
}

impl<P: Counter, C, V, A: Allocator> Clone for Target<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Target<'_, P, C, V, A> {}

impl<'a, P: Counter, C, V, A: Allocator> Target<'a, P, C, V, A> {
  /// The value of the key that ends here.
  #[inline]
  pub(crate) fn value(self) -> Option<&'a V> {
    match self {
      Self::Node(node) => node.value(),
      Self::Value(value) => Some(value),
    }
  }

  /// A copy of the value, if there is one and it is plain.
  #[inline]
  pub(crate) fn copy_value(self) -> Option<V> {
    if is_plain::<V>() {
      self.value().map(copy_plain)
    } else {
      None
    }
  }

  /// The node, if it has edges.
  #[inline]
  pub(crate) fn with_edges(self) -> Option<Node<'a, P, C, V, A>> {
    match self {
      Self::Node(node) if node.len() > 0 => Some(node),
      _ => None,
    }
  }

  /// The number of edges below.
  #[inline]
  pub(crate) fn len(self) -> usize {
    match self {
      Self::Node(node) => node.len(),
      Self::Value(_) => 0,
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Edge<P, C, V, A> {
  #[inline]
  pub(crate) fn label(&self) -> &[C] {
    self.parts.as_slice()
  }

  #[inline]
  pub(crate) const fn label_len(&self) -> usize {
    self.parts.len()
  }

  /// Whether the label lies where it should, in the edge or in a buffer.
  #[cfg(any(test, fuzzing))]
  pub(crate) const fn label_is_in_place(&self) -> bool {
    self.parts.suits(self.parts.len())
  }

  /// The room that [`Link::join_edge`] needs to put the label of `low` behind this one, or
  /// none if it is here already.
  #[inline]
  pub(crate) fn room_for<'a>(&self, low: &Self, alloc: &'a A) -> Result<Room<'a, C, A>, NoRoom> {
    Label::room_for(&self.parts, &low.parts, alloc)
  }

  /// The first 16 bytes of the label, and more bytes behind it if it is shorter. Only for
  /// a label of bytes that lies in the edge.
  #[inline]
  pub(crate) fn word(&self) -> Option<u128> {
    self.parts.word()
  }

  #[inline]
  pub(crate) fn target(&self) -> Target<'_, P, C, V, A> {
    match self.child() {
      Some(link) => Target::Node(link.node()),
      // SAFETY: I4: the bits are those of a `V`.
      None => Target::Value(unsafe { &*(&raw const self.end.value).cast::<V>() }),
    }
  }

  /// The link to the node, if the edge leads to one.
  #[inline]
  pub(crate) fn child(&self) -> Option<&Link<P, C, V, A>> {
    // SAFETY: I4.
    (!self.has_value()).then(|| unsafe { &*self.end.node })
  }

  #[inline]
  fn child_mut(&mut self) -> Option<&mut Link<P, C, V, A>> {
    if self.has_value() {
      None
    } else {
      // SAFETY: I4.
      Some(unsafe { &mut *self.end.node })
    }
  }

  #[inline]
  fn has_value(&self) -> bool {
    is_plain::<V>() && self.parts.mark()
  }

  /// The end once more: another link to the node, or the same plain value.
  #[inline]
  fn share_end(&self) -> End<P, C, V, A> {
    match self.child() {
      Some(link) => End::Node(link.clone()),
      // SAFETY: I4.
      None => End::Value(unsafe { self.end.value }),
    }
  }

  /// Takes the end out.
  ///
  /// # Safety
  ///
  /// Nobody looks at it again before there is another one.
  #[inline]
  unsafe fn take_end(&mut self) -> End<P, C, V, A> {
    // SAFETY: I4, and by the contract a link moves out once.
    unsafe {
      if self.has_value() {
        End::Value(self.end.value)
      } else {
        End::Node(ManuallyDrop::take(&mut self.end.node))
      }
    }
  }

  /// Puts an end where there is none.
  #[inline]
  fn put_end(&mut self, end: End<P, C, V, A>) {
    let (is_value, end) = match end {
      End::Node(link) => (
        false,
        RawEnd {
          node: ManuallyDrop::new(link),
        },
      ),
      End::Value(value) => (true, RawEnd { value }),
    };
    self.parts.set_mark(is_value);
    self.end = end;
  }

  /// Leads to `end` from here on. Gives back what it has led to. Only moves.
  #[inline]
  fn replace_end(&mut self, end: End<P, C, V, A>) -> End<P, C, V, A> {
    // SAFETY: The new one follows at once.
    let old = unsafe { self.take_end() };
    self.put_end(end);
    old
  }

  /// A copy that leads to the same, if the label is of bytes and lies in the edge itself.
  /// It needs no room, and nothing here is foreign code.
  #[inline]
  fn copy_short(&self) -> Option<Self> {
    let parts = self.parts.copy_short()?;
    if let Some(link) = self.child() {
      // The copy is one more link.
      P::raise(link.strong());
    }
    // SAFETY: I4, and the label has its mark. The link is counted, and a copy of the bits
    // of a plain value is a clone.
    let end = unsafe { ptr::read(&self.end) };
    Some(Self { parts, end })
  }
}

/// A label without components: the room for a longer one, or a place that an edit leaves
/// over. `None` if there is nothing to make or to free.
pub(crate) type Room<'a, C, A> = Option<Label<C, &'a A>>;

/// An edge in hand, in no node. Its drop frees it, so no failure can lose one.
pub(crate) struct Loose<'a, P: Counter, C, V, A: Allocator> {
  edge: ManuallyDrop<Edge<P, C, V, A>>,
  alloc: &'a A,
}

impl<'a, P: Counter, C, V, A: Allocator> Loose<'a, P, C, V, A> {
  #[inline]
  fn new(label: Label<C, &'a A>, end: End<P, C, V, A>) -> Self {
    let (parts, alloc) = label.into_parts();
    let value = Bits::uninit();
    let end_to_come = RawEnd { value };
    let mut edge = Edge {
      parts,
      end: end_to_come,
    };
    edge.put_end(end);
    let edge = ManuallyDrop::new(edge);
    Self { edge, alloc }
  }

  /// # Safety
  ///
  /// The edge is not used any more after this.
  #[inline]
  unsafe fn take_parts(&mut self) -> (Label<C, &'a A>, End<P, C, V, A>) {
    // SAFETY: By the contract both move out once. I5 for the parts.
    unsafe {
      let end = self.edge.take_end();
      let parts = ptr::read(&self.edge.parts);
      (Label::from_parts(parts, self.alloc), end)
    }
  }

  /// The edge, for a node. Whoever takes it has to free it.
  #[inline]
  fn into_edge(self) -> Edge<P, C, V, A> {
    let mut loose = ManuallyDrop::new(self);
    // SAFETY: The edge is moved out once, and `loose` is not used any more.
    unsafe { ManuallyDrop::take(&mut loose.edge) }
  }

  #[inline]
  fn label(&self) -> &[C] {
    self.edge.label()
  }

  /// To a value: in the edge itself if it is plain, else in a node of its own.
  #[inline]
  pub(crate) fn leaf(label: Label<C, A>, value: V, alloc: &'a A) -> Result<Self, NoRoom>
  where
    A: SharedAllocator,
  {
    let label = label.lend(alloc);
    let end = if is_plain::<V>() {
      End::Value(to_bits(value))
    } else {
      End::Node(Link::leaf(value, alloc)?)
    };
    Ok(Self::new(label, end))
  }

  /// To this node.
  #[cfg(test)]
  pub(super) fn to(label: Label<C, A>, child: Link<P, C, V, A>, alloc: &'a A) -> Self
  where
    A: SharedAllocator,
  {
    Self::new(label.lend(alloc), End::Node(child))
  }

  /// A copy that leads to the same.
  #[inline]
  pub(crate) fn copy_of(edge: &Edge<P, C, V, A>, alloc: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let label = Label::copy_of_parts(&edge.parts, alloc)?;
    Ok(Self::new(label, edge.share_end()))
  }

  /// A copy of `edge` that leads to this plain value.
  pub(crate) fn to_value(edge: &Edge<P, C, V, A>, value: V, alloc: &'a A) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let label = Label::copy_of_parts(&edge.parts, alloc)?;
    Ok(Self::new(label, End::Value(to_bits(value))))
  }

  /// A copy of `edge`, which leads to a value. The copy leads to a node with that value,
  /// and with a leaf with `value` behind `rest`.
  pub(crate) fn below(
    edge: &Edge<P, C, V, A>,
    rest: Label<C, A>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: SharedAllocator,
  {
    let link = Link::above(edge, rest, value, alloc)?;
    let label = Label::copy_of_parts(&edge.parts, alloc)?;
    Ok(Self::new(label, End::Node(link)))
  }

  /// A copy of `up` and `low` in one, which leads to where `low` does.
  pub(crate) fn joined(
    up: &Edge<P, C, V, A>,
    low: &Edge<P, C, V, A>,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
  {
    let (first, second) = (up.label(), low.label());
    let mut label = Label::with_room(first.len() + second.len(), alloc)?;
    label.extend(first);
    label.extend(second);
    Ok(Self::new(label, low.share_end()))
  }

  /// A copy of `edge` with a new node after `n` components. That node gets
  /// `value`, or a leaf with `value` behind `rest`, and leads on to where `edge` does.
  pub(crate) fn middle(
    edge: &Edge<P, C, V, A>,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Component,
    A: SharedAllocator,
  {
    let Middle { mut link, edges } = Middle::new(edge, n, rest, value, alloc)?;
    let (head, tail) = edge.label().split_at(n);
    let head = Label::copy_of(head, alloc)?;
    let tail = Label::copy_of(tail, alloc)?;
    edges.fill(&mut link, Loose::new(tail, edge.share_end()));
    Ok(Self::new(head, End::Node(link)))
  }
}

impl<P: Counter, C, V, A: Allocator> Drop for Loose<'_, P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: This is the last use of the edge.
    let (label, end) = unsafe { self.take_parts() };
    // The label is freed also if this unwinds.
    drop(end);
    drop(label);
  }
}

/// A node that will stand in the middle of an edge, with the room for its edges.
struct Middle<'a, P: Counter, C, V, A: Allocator> {
  link: Link<P, C, V, A>,
  edges: MiddleEdges<'a, P, C, V, A>,
}

/// The edges of a middle node, with all that they bring to its first components.
struct MiddleEdges<'a, P: Counter, C, V, A: Allocator> {
  /// For the old edge, whose label then begins behind the node.
  old: First<C>,
  /// The edge that a new key brings, if it does not end at the node.
  new: Option<NewEdge<'a, P, C, V, A>>,
  /// The index of the new edge.
  new_at: usize,
}

type NewEdge<'a, P, C, V, A> = (Loose<'a, P, C, V, A>, First<C>);

impl<'a, P: Counter, C: Clone, V, A: SharedAllocator> Middle<'a, P, C, V, A> {
  /// For the place after `n` components of `edge`.
  fn new(
    edge: &Edge<P, C, V, A>,
    n: usize,
    rest: Option<Label<C, A>>,
    value: V,
    alloc: &'a A,
  ) -> Result<Self, NoRoom>
  where
    C: Component,
  {
    let label = edge.label();
    assert!(0 < n && n < label.len());
    let old = First::of(&label[n]);
    let Some(rest) = rest else {
      let mut link = Link::with_room(2, alloc)?;
      link.replace_value(Some(value));
      let (new, new_at) = (None, 0);
      return Ok(Self {
        link,
        edges: MiddleEdges { old, new, new_at },
      });
    };
    let new_at = usize::from(rest[0].order(&label[n]).is_ge());
    let first = First::of(&rest[0]);
    let new = Some((Loose::leaf(rest, value, alloc)?, first));
    Ok(Self {
      link: Link::with_room(2, alloc)?,
      edges: MiddleEdges { old, new, new_at },
    })
  }
}

impl<P: Counter, C, V, A: Allocator> MiddleEdges<'_, P, C, V, A> {
  /// Puts the edges into their node, which has none yet. Only moves.
  fn fill(self, middle: &mut Link<P, C, V, A>, old: Loose<'_, P, C, V, A>) {
    match self.new {
      Some((new, first)) if self.new_at == 0 => {
        middle.append_edge(new, first);
        middle.append_edge(old, self.old);
      }
      Some((new, first)) => {
        middle.append_edge(old, self.old);
        middle.append_edge(new, first);
      }
      None => middle.append_edge(old, self.old),
    }
  }
}

/// What an edge brings to the first components of its node.
enum First<C> {
  None,
  Byte(u8),
  Component(C),
}

impl<C> First<C> {
  #[inline]
  fn of(component: &C) -> Self
  where
    C: Clone,
  {
    match byte(component) {
      Some(byte) => Self::Byte(byte),
      None if mem::needs_drop::<C>() => Self::None,
      None => Self::Component(component.clone()),
    }
  }
}

// ----------------------------------------------------------------- blocks, links

type HeadPtr<P> = NonNull<Head<P>>;

#[repr(C)]
struct Head<P: Counter> {
  word: Word<P>,
  len: u32,
  /// The edges there is room for, and [`HAS_VALUE`].
  room: u32,
}

/// The number of links while the node lives. Once the last link has gone, the next
/// block in the list of [`Rest`].
#[cfg(not(all(test, loom)))]
union Word<P: Counter> {
  count: ManuallyDrop<P::Count>,
  next: Option<HeadPtr<P>>,
}

#[cfg(not(all(test, loom)))]
impl<P: Counter> Word<P> {
  #[inline]
  fn new() -> Self {
    Self {
      count: ManuallyDrop::new(P::one()),
    }
  }

  // SAFETY: The caller knows that the word holds the link of the list.
  #[inline]
  unsafe fn next(this: *const Self) -> Option<HeadPtr<P>> {
    // SAFETY: By the contract above.
    unsafe { (*this).next }
  }

  // SAFETY: The caller owns the word, and nobody reads it as a count any more.
  #[inline]
  unsafe fn set_next(this: *mut Self, next: Option<HeadPtr<P>>) {
    // SAFETY: By the contract above.
    unsafe { (*this).next = next }
  }
}

/// Loom's atomics are not one word, so the two lie side by side here. Writing
/// `next` still fails the model while another thread can reach the count.
#[cfg(all(test, loom))]
struct Word<P: Counter> {
  count: P::Count,
  next: UnsafeCell<Option<HeadPtr<P>>>,
}

#[cfg(all(test, loom))]
impl<P: Counter> Word<P> {
  fn new() -> Self {
    Self {
      count: P::one(),
      next: UnsafeCell::new(None),
    }
  }

  // SAFETY: The caller owns the word.
  unsafe fn next(this: *const Self) -> Option<HeadPtr<P>> {
    // SAFETY: By the contract above. Loom checks it.
    unsafe { (&(*this).next).with(|next| *next) }
  }

  // SAFETY: The caller owns the word.
  unsafe fn set_next(this: *mut Self, next: Option<HeadPtr<P>>) {
    // SAFETY: By the contract above. Loom checks it.
    unsafe {
      P::assert_alone(&mut (*this).count);
      (&(*this).next).with_mut(|slot| *slot = next);
    }
  }
}

/// The places in a block, as functions of its room (I1).
struct Shape<P, C, V, A>(PhantomData<(P, C, V, A)>);

impl<P: Counter, C, V, A: Allocator> Shape<P, C, V, A> {
  /// Whether the value lies in front of the first components. Its place is then the
  /// same in every block. Behind a large one they would not be in the cache line of the
  /// head any more, which every search reads.
  const VALUE_IN_FRONT: bool =
    size_of::<V>() <= 3 * size_of::<usize>() && align_of::<V>() <= align_of::<u64>();

  const ALLOC: usize = size_of::<Head<P>>().next_multiple_of(align_of::<A>());
  /// The place of a value in front.
  const VALUE: usize = (Self::ALLOC + size_of::<A>()).next_multiple_of(align_of::<V>());
  const FIRSTS: usize = {
    let end = if Self::VALUE_IN_FRONT {
      Self::VALUE + size_of::<V>()
    } else {
      Self::ALLOC + size_of::<A>()
    };
    end.next_multiple_of(align_of::<C>())
  };
  const ALIGN: usize = larger(
    larger(align_of::<Head<P>>(), align_of::<A>()),
    larger(
      align_of::<C>(),
      larger(align_of::<Edge<P, C, V, A>>(), align_of::<V>()),
    ),
  );

  /// With this room the size of a block is an `isize` still, whatever lies between its
  /// parts. The build fails for a value with which there can be no block.
  const LIMIT: usize = {
    let fixed = Self::FIRSTS + BYTES + size_of::<V>() + 3 * Self::ALIGN;
    assert!(fixed <= isize::MAX as usize, "the value is too large");
    let edge = size_of::<Edge<P, C, V, A>>() + size_of::<C>();
    (isize::MAX as usize - fixed) / edge
  };

  /// The place of the edges behind so many bytes of first components.
  const fn behind(firsts: usize) -> usize {
    (Self::FIRSTS + firsts).next_multiple_of(align_of::<Edge<P, C, V, A>>())
  }

  /// The place of the edges. Only for a block with room for one at least.
  #[inline]
  fn edges(room: usize) -> usize {
    debug_assert!(room > 0);
    if is_byte::<C>() {
      // One of two numbers that are known in advance.
      if room <= LIST {
        const { Self::behind(LIST) }
      } else {
        const { Self::behind(BYTES) }
      }
    } else if mem::needs_drop::<C>() {
      const { Self::behind(0) }
    } else {
      Self::behind(room * size_of::<C>())
    }
  }

  /// The end of the edges.
  #[inline]
  fn end(room: usize) -> usize {
    if room == 0 {
      Self::FIRSTS
    } else {
      Self::edges(room) + room * size_of::<Edge<P, C, V, A>>()
    }
  }

  #[inline]
  fn value(room: usize) -> usize {
    if Self::VALUE_IN_FRONT {
      Self::VALUE
    } else {
      Self::end(room).next_multiple_of(align_of::<V>())
    }
  }

  /// The layout of a block.
  ///
  /// # Safety
  ///
  /// `room` is not above [`most`](Self::most).
  #[inline]
  unsafe fn layout(room: usize) -> Layout {
    let size = if Self::VALUE_IN_FRONT {
      Self::end(room)
    } else {
      Self::value(room) + size_of::<V>()
    };
    // SAFETY: The alignment is that of a type. By the contract and `LIMIT` the size fits
    // into an `isize`, also when it is rounded up to it.
    unsafe { Layout::from_size_align_unchecked(size, Self::ALIGN) }
  }

  /// The most edges that a node can have.
  #[inline]
  fn most() -> usize {
    let most = if is_byte::<C>() { BYTES } else { MOST };
    most.min(Self::LIMIT)
  }
}

const fn larger(a: usize, b: usize) -> usize {
  if a > b { a } else { b }
}

/// An owner of a node. Clones share the node, and the last one to go frees it.
#[repr(transparent)]
pub(crate) struct Link<P: Counter, C, V, A: Allocator> {
  /// As the allocator gave it, so it may reach the whole block. No reference to a
  /// `Head` is ever made: it could reach only that.
  block: HeadPtr<P>,
  own: PhantomData<(C, V, A)>,
}

/// A block, for the functions that look into it.
struct Block<P: Counter, C, V, A: Allocator>(HeadPtr<P>, PhantomData<(C, V, A)>);

impl<P: Counter, C, V, A: Allocator> Clone for Block<P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Block<P, C, V, A> {}

/// # Safety
///
/// All functions here: the block is allocated and its head is initialized. Whoever
/// reads or writes a place that they give knows from I2 to I4 whether it is
/// initialized, and from I6 or a living link that nobody else writes or reads it.
impl<P: Counter, C, V, A: Allocator> Block<P, C, V, A> {
  #[inline]
  unsafe fn len(self) -> usize {
    // SAFETY: By the contract of all functions here.
    unsafe { (*self.0.as_ptr()).len as usize }
  }

  #[inline]
  unsafe fn set_len(self, len: usize) {
    // SAFETY: By the contract. No node has more than `MOST` edges.
    unsafe { (*self.0.as_ptr()).len = len as u32 }
  }

  #[inline]
  unsafe fn room(self) -> usize {
    // SAFETY: By the contract.
    unsafe { ((*self.0.as_ptr()).room & !HAS_VALUE) as usize }
  }

  #[inline]
  unsafe fn has_value(self) -> bool {
    // SAFETY: By the contract.
    unsafe { (*self.0.as_ptr()).room & HAS_VALUE != 0 }
  }

  #[inline]
  unsafe fn set_has_value(self, has_value: bool) {
    // SAFETY: By the contract.
    unsafe {
      let room = &raw mut (*self.0.as_ptr()).room;
      *room = *room & !HAS_VALUE | if has_value { HAS_VALUE } else { 0 };
    }
  }

  #[inline]
  unsafe fn alloc(self) -> NonNull<A> {
    // SAFETY: I1: the place lies in the block.
    unsafe { self.0.byte_add(Shape::<P, C, V, A>::ALLOC) }.cast()
  }

  #[inline]
  unsafe fn firsts(self) -> NonNull<C> {
    // SAFETY: I1.
    unsafe { self.0.byte_add(Shape::<P, C, V, A>::FIRSTS) }.cast()
  }

  /// The first edge. For a block with room for edges.
  #[inline]
  unsafe fn edges(self) -> NonNull<Edge<P, C, V, A>> {
    // SAFETY: I1.
    unsafe { self.0.byte_add(Shape::<P, C, V, A>::edges(self.room())) }.cast()
  }

  #[inline]
  unsafe fn value(self) -> NonNull<V> {
    // SAFETY: I1.
    unsafe { self.0.byte_add(Shape::<P, C, V, A>::value(self.room())) }.cast()
  }

  /// Frees the memory. All that was in it has moved out or is dropped, but for the
  /// allocator.
  #[inline]
  unsafe fn free(self) {
    // SAFETY: By the contract.
    unsafe {
      if size_of::<A>() <= 2 * size_of::<usize>() {
        self.deallocate();
      } else {
        self.deallocate_apart();
      }
    }
  }

  #[inline(always)]
  unsafe fn deallocate(self) {
    // SAFETY: The allocator is moved out once, so that it stays while it frees the
    // block, with the layout that this room gave the block when it was made (I1).
    unsafe {
      let layout = Shape::<P, C, V, A>::layout(self.room());
      let alloc = self.alloc().read();
      alloc.deallocate(self.0.cast(), layout);
    }
  }

  /// Keeps a large allocator out of the frames above.
  #[inline(never)]
  unsafe fn deallocate_apart(self) {
    // SAFETY: By the contract.
    unsafe { self.deallocate() }
  }
}

impl<P: Counter, C, V, A: Allocator> Block<P, C, V, A> {
  /// A block with one link, for the caller, and nothing in it. The allocator is still
  /// missing.
  fn allocate(room: usize, alloc: &A) -> Result<Self, NoRoom> {
    assert!(room <= Shape::<P, C, V, A>::most(), "too many edges");
    // SAFETY: As asserted.
    let layout = unsafe { Shape::<P, C, V, A>::layout(room) };
    let Ok(ptr) = alloc.allocate(layout) else {
      return Err(NoRoom::new(layout));
    };
    let ptr = ptr.cast::<Head<P>>();
    // SAFETY: The block is ours alone, and large enough for all its places (I1).
    unsafe {
      ptr.write(Head {
        word: Word::new(),
        len: 0,
        room: room as u32,
      });
      let block = Self(ptr, PhantomData);
      if is_byte::<C>() && room > LIST {
        block.table().write([0; BYTES]);
      } else if is_byte::<C>() && room > 0 {
        block.list().write([0; LIST]);
      }
      Ok(block)
    }
  }

  /// The list of bytes. For a block of bytes with room for 1 to [`LIST`] edges.
  #[inline]
  unsafe fn list(self) -> NonNull<[u8; LIST]> {
    // SAFETY: By the contract of all functions here.
    unsafe { self.firsts() }.cast()
  }

  /// The table of bytes. For a block of bytes with room for more edges.
  #[inline]
  unsafe fn table(self) -> NonNull<[u8; BYTES]> {
    // SAFETY: By the contract.
    unsafe { self.firsts() }.cast()
  }

  /// Makes room for a first component at `at`, behind which `len - at` lie, and puts it
  /// there.
  unsafe fn add_first(self, at: usize, first: First<C>) {
    // SAFETY: By the contract, with `at <= len < room`. I3 says what there is.
    unsafe {
      let behind = self.len() - at;
      match first {
        First::None => {}
        First::Byte(byte) if self.room() <= LIST => {
          let place = self.list().cast::<u8>().add(at);
          if behind > 0 {
            place.copy_to(place.add(1), behind);
          }
          place.write(byte);
        }
        First::Byte(byte) => self.shift_ranks(byte, 1),
        First::Component(component) => {
          let place = self.firsts().add(at);
          if behind > 0 {
            place.copy_to(place.add(1), behind);
          }
          place.write(component);
        }
      }
    }
  }

  /// Takes the first component of edge `i` out. It has no destructor.
  unsafe fn cut_first(self, i: usize, component: &C) {
    // SAFETY: By the contract, with `i < len`. I3 says what there is.
    unsafe {
      let behind = self.len() - i - 1;
      match byte(component) {
        Some(_) if self.room() <= LIST => {
          let place = self.list().cast::<u8>().add(i);
          if behind > 0 {
            place.add(1).copy_to(place, behind);
          }
        }
        Some(byte) => self.shift_ranks(byte, -1),
        None if mem::needs_drop::<C>() => {}
        None => {
          let place = self.firsts().add(i);
          if behind > 0 {
            place.add(1).copy_to(place, behind);
          }
        }
      }
    }
  }

  /// Changes the table when an edge that begins with `byte` comes or goes.
  #[inline]
  unsafe fn shift_ranks(self, byte: u8, by: i8) {
    // SAFETY: By the contract of the callers there is a table, and I3.
    let ranks = unsafe { self.table().as_mut() };
    for rank in &mut ranks[usize::from(byte) + 1..] {
      // A key type that lies can count past 255.
      *rank = rank.wrapping_add_signed(by);
    }
  }

  /// Builds the table of a block of bytes from its edges.
  unsafe fn build_table(self) {
    let mut ranks = [0u8; BYTES];
    // SAFETY: By the contract: I2 for the edges, I3 for the table.
    unsafe {
      let edges = slice::from_raw_parts(self.edges().as_ptr(), self.len());
      for byte in edges.iter().filter_map(|edge| byte(&edge.label()[0])) {
        let count = &mut ranks[usize::from(byte)];
        *count = count.wrapping_add(1);
      }
      let mut below = 0u8;
      for rank in &mut ranks {
        let count = mem::replace(rank, below);
        below = below.wrapping_add(count);
      }
      self.table().write(ranks);
    }
  }
}

// SAFETY: Counts are atomic. Any owner can share the node, and the last owner
// can destroy the node and its allocator on its own thread.
unsafe impl<C, V, A> Send for Link<ArcKind, C, V, A>
where
  C: Send + Sync,
  V: Send + Sync,
  A: Allocator + Send + Sync,
{
}
// SAFETY: A shared borrow permits both reading the node and cloning an owner.
unsafe impl<C, V, A> Sync for Link<ArcKind, C, V, A>
where
  C: Send + Sync,
  V: Send + Sync,
  A: Allocator + Send + Sync,
{
}

impl<P: Counter, C, V, A: Allocator> Link<P, C, V, A> {
  #[inline]
  fn block(&self) -> Block<P, C, V, A> {
    Block(self.block, PhantomData)
  }

  /// The block, to change it. The node must be ours, which is checked once more here.
  #[inline]
  fn ours(&mut self) -> Block<P, C, V, A> {
    assert!(self.is_ours(), "a shared node is never changed");
    self.block()
  }

  #[inline]
  fn strong(&self) -> &P::Count {
    // SAFETY: While there is a link, the word is a count. Borrow only this
    // field, so another owner's last decrement can end before the node changes.
    unsafe { &(*self.block.as_ptr()).word.count }
  }

  /// Whether this is the only link. `false` can be out of date at once, when
  /// another owner lets go. `true` stays true until `self` is cloned.
  #[inline]
  pub(crate) fn is_ours(&self) -> bool {
    P::get(self.strong()) == 1
  }

  #[inline]
  pub(crate) fn node(&self) -> Node<'_, P, C, V, A> {
    Node {
      block: self.block,
      own: PhantomData,
    }
  }

  #[cfg(test)]
  pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
    self.block == other.block
  }

  #[cfg(any(test, fuzzing))]
  pub(crate) fn strong_count(&self) -> usize {
    P::get(self.strong())
  }

  /// Gives up the link. The last owner gets the block and has to free it.
  #[inline]
  fn let_go(self) -> Option<Block<P, C, V, A>> {
    let link = ManuallyDrop::new(self);
    P::lower(link.strong()).then_some(link.block())
  }

  // ---- What can fail.

  /// A node without a value and without edges, with room for this many edges.
  pub(crate) fn with_room(room: usize, alloc: &A) -> Result<Self, NoRoom>
  where
    A: SharedAllocator,
  {
    let alloc = alloc.clone();
    let block = Block::<P, C, V, A>::allocate(room, &alloc)?;
    // SAFETY: The place is free (I1). With the allocator the block is whole.
    unsafe { block.alloc().write(alloc) };
    Ok(Self {
      block: block.0,
      own: PhantomData,
    })
  }

  /// A node that has only a value.
  pub(crate) fn leaf(value: V, alloc: &A) -> Result<Self, NoRoom>
  where
    A: SharedAllocator,
  {
    let mut link = Self::with_room(0, alloc)?;
    link.replace_value(Some(value));
    Ok(link)
  }

  /// A node with the plain value that `edge` leads to, and with a leaf with `value`
  /// behind `rest`.
  fn above(edge: &Edge<P, C, V, A>, rest: Label<C, A>, value: V, alloc: &A) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: SharedAllocator,
  {
    let End::Value(above) = edge.share_end() else {
      panic!("a value");
    };
    let mut link = Self::with_room(2, alloc)?;
    // SAFETY: I4.
    link.replace_value(Some(unsafe { from_bits(above) }));
    link.insert_edge(0, Loose::leaf(rest, value, alloc)?)?;
    Ok(link)
  }

  /// A copy with this value and this change. It has exactly the room that it needs, and
  /// its edges lead to the same nodes.
  pub(crate) fn copy(
    &self,
    value: Option<V>,
    change: Change<'_, P, C, V, A>,
    alloc: &A,
  ) -> Result<Self, NoRoom>
  where
    C: Clone,
    A: SharedAllocator,
  {
    let edges = self.node().edges();
    // What a table has to follow. An edge in the place of another one begins like it.
    let shift = match &change {
      Change::Cut(i) => byte(&edges[*i].label()[0]).map(|byte| (byte, -1)),
      Change::Add(_, edge) => byte(&edge.label()[0]).map(|byte| (byte, 1)),
      Change::None | Change::Put(..) => None,
    };
    let (before, new, behind) = match change {
      Change::None => (edges, None, &edges[edges.len()..]),
      Change::Cut(i) => (&edges[..i], None, &edges[i + 1..]),
      Change::Put(i, edge) => (&edges[..i], Some(edge), &edges[i + 1..]),
      Change::Add(at, edge) => (&edges[..at], Some(edge), &edges[at..]),
    };
    let room = before.len() + usize::from(new.is_some()) + behind.len();
    // A node like any other from here on: if something fails, its drop frees the
    // edges that are there.
    let mut copy = Self::with_room(room, alloc)?;
    copy.replace_value(value);
    if !before.is_empty() {
      copy.push_copies(before, alloc)?;
    }
    if let Some(new) = new {
      copy.push_edge(new);
    }
    if !behind.is_empty() {
      copy.push_copies(behind, alloc)?;
    }
    if is_byte::<C>() && room > LIST {
      let (old, new) = (self.block(), copy.block());
      // SAFETY: Both nodes are alive, and the copy is ours. It has a table, and the old
      // one has one if it has the room.
      unsafe {
        if old.room() > LIST {
          new.table().write(old.table().read());
          if let Some((byte, by)) = shift {
            new.shift_ranks(byte, by);
          }
        } else {
          new.build_table();
        }
      }
    }
    Ok(copy)
  }

  /// Puts copies of these edges, one at least, behind those of a new node. A table is made
  /// later, at once for all edges.
  fn push_copies(&mut self, edges: &[Edge<P, C, V, A>], alloc: &A) -> Result<(), NoRoom>
  where
    C: Clone,
  {
    let block = self.ours();
    // SAFETY: The block is alive.
    let (len, room) = unsafe { (block.len(), block.room()) };
    assert!(!edges.is_empty() && edges.len() <= room - len);
    // SAFETY: So there is room for edges.
    let place = unsafe { block.edges() };
    for (i, edge) in (len..).zip(edges) {
      if let Some(copy) = edge.copy_short() {
        // SAFETY: I6, and there is room for all of them. The node has `i` edges, because
        // every turn adds one. Nothing here is foreign code.
        unsafe {
          if room <= LIST
            && let Some(byte) = byte(&copy.label()[0])
          {
            block.list().cast::<u8>().add(i).write(byte);
          }
          place.add(i).write(copy);
          block.set_len(i + 1);
        }
      } else {
        self.push_edge(Loose::copy_of(edge, alloc)?);
      }
    }
    Ok(())
  }

  /// Puts an edge behind the others of a new node. A table is built later, at once
  /// for all edges.
  fn push_edge(&mut self, edge: Loose<'_, P, C, V, A>)
  where
    C: Clone,
  {
    let first = match First::of(&edge.label()[0]) {
      First::Byte(_) if self.node().room() > LIST => First::None,
      first => first,
    };
    self.append_edge(edge, first);
  }

  /// Puts an edge at index `at`.
  pub(crate) fn insert_edge(&mut self, at: usize, edge: Loose<'_, P, C, V, A>) -> Result<(), NoRoom>
  where
    C: Clone,
  {
    let block = self.ours();
    // SAFETY: The block is alive.
    let (len, room) = unsafe { (block.len(), block.room()) };
    assert!(at <= len);
    let first = First::of(&edge.label()[0]);
    if len == room {
      self.grow()?;
    }
    self.put_edge(at, edge, first);
    Ok(())
  }

  /// Moves all into a block with twice the room.
  #[cold]
  fn grow(&mut self) -> Result<(), NoRoom> {
    let old = self.ours();
    // SAFETY: I6: the only link is `self`. Everything in the old block moves once, and
    // its places are not read any more. Between the allocation and the end of the
    // moves nothing is foreign code.
    unsafe {
      let (len, old_room) = (old.len(), old.room());
      let most = Shape::<P, C, V, A>::most();
      // Without this a block could get no larger. A key type that lies can add an edge
      // to a node that has one for each byte.
      assert!(len < most, "too many edges");
      let room = (2 * old_room).max(4).min(most);
      let new = Block::<P, C, V, A>::allocate(room, old.alloc().as_ref())?;

      old.alloc().copy_to_nonoverlapping(new.alloc(), 1);
      if len > 0 {
        old.edges().copy_to_nonoverlapping(new.edges(), len);
      }
      if old.has_value() {
        old.value().copy_to_nonoverlapping(new.value(), 1);
        new.set_has_value(true);
      }
      new.set_len(len);
      if !is_byte::<C>() {
        if !mem::needs_drop::<C>() {
          old.firsts().copy_to_nonoverlapping(new.firsts(), len);
        }
      } else if old_room > LIST {
        new.table().write(old.table().read());
      } else if room > LIST {
        new.build_table();
      } else if old_room > 0 {
        new.list().write(old.list().read());
      }
      self.block = new.0;
      // Last, because it can unwind.
      let layout = Shape::<P, C, V, A>::layout(old_room);
      new.alloc().as_ref().deallocate(old.0.cast(), layout);
    }
    Ok(())
  }

  /// Puts a new node into edge `i`, after `n` components. That node gets `value`,
  /// or a leaf with `value` behind `rest`. Both halves of the label are moved. Gives back
  /// what [`Label::cut_off`] leaves over, to be dropped last.
  #[inline]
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
    A: SharedAllocator,
  {
    let edge = self.edge_mut(i);
    let Middle { link, edges } = Middle::new(edge, n, rest, value, alloc)?;
    if edge.parts.is_inline() || edge.parts.suits(n) {
      let tail = Label::take_tail(&mut edge.parts, n, alloc)?;
      // From here on it only moves.
      let old = edge.replace_end(End::Node(link));
      let middle = edge.child_mut().expect("it was put there");
      edges.fill(middle, Loose::new(tail, old));
      return Ok(None);
    }
    // SAFETY: I5.
    let (tail, left_over) = unsafe { Label::cut_off(&mut edge.parts, n, alloc) }?;

    // From here on it only moves.
    let old = edge.replace_end(End::Node(link));
    let middle = edge.child_mut().expect("it was put there");
    edges.fill(middle, Loose::new(tail, old));
    Ok(left_over)
  }

  /// Puts a node behind edge `i`, which leads to a value. The node gets that value, and
  /// a leaf with `value` behind `rest`.
  pub(crate) fn split_leaf(
    &mut self,
    i: usize,
    rest: Label<C, A>,
    value: V,
    alloc: &A,
  ) -> Result<(), NoRoom>
  where
    C: Clone,
    A: SharedAllocator,
  {
    let edge = self.edge_mut(i);
    let link = Self::above(edge, rest, value, alloc)?;
    edge.replace_end(End::Node(link));
    Ok(())
  }

  // ---- What only moves.

  #[inline]
  fn edge_mut(&mut self, i: usize) -> &mut Edge<P, C, V, A> {
    let block = self.ours();
    // SAFETY: I2 and I6, for as long as the borrow of the link.
    unsafe {
      assert!(i < block.len());
      block.edges().add(i).as_mut()
    }
  }

  /// The link behind edge `i`, which leads to a node.
  #[inline]
  pub(crate) fn child_mut(&mut self, i: usize) -> &mut Self {
    self.edge_mut(i).child_mut().expect("a node")
  }

  /// Puts another value behind edge `i`, which leads to one. Gives back the old one.
  #[inline]
  pub(crate) fn replace_leaf(&mut self, i: usize, value: V) -> V {
    let edge = self.edge_mut(i);
    assert!(edge.has_value(), "a value");
    let End::Value(old) = edge.replace_end(End::Value(to_bits(value))) else {
      unreachable!("a value");
    };
    // SAFETY: I4.
    unsafe { from_bits(old) }
  }

  /// Edge `i` leads to a node with a plain value, and to nothing else that stays. From
  /// here on it leads to that value itself. Gives back an edge to the node.
  pub(crate) fn fold_node<'a>(&mut self, i: usize, alloc: &'a A) -> Loose<'a, P, C, V, A> {
    let edge = self.edge_mut(i);
    let node = Target::Node(edge.child().expect("a node").node());
    let value = node.copy_value().expect("a plain value");
    let old = edge.replace_end(End::Value(to_bits(value)));
    Loose::new(Label::empty(alloc), old)
  }

  #[inline]
  pub(crate) fn replace_value(&mut self, value: Option<V>) -> Option<V> {
    let block = self.ours();
    // SAFETY: I4 and I6. The old value moves out before the new one takes its place.
    unsafe {
      let old = block.has_value().then(|| block.value().read());
      block.set_has_value(value.is_some());
      if let Some(value) = value {
        block.value().write(value);
      }
      old
    }
  }

  /// Puts an edge behind the others, for which there is room. `first` is what it brings
  /// to the first components.
  #[inline]
  fn append_edge(&mut self, edge: Loose<'_, P, C, V, A>, first: First<C>) {
    let block = self.ours();
    // SAFETY: I6. There is room behind the edges, which is checked. Nothing here is
    // foreign code, so the edge is whole and counted when some runs again.
    unsafe {
      let len = block.len();
      assert!(len < block.room());
      block.add_first(len, first);
      block.edges().add(len).write(edge.into_edge());
      block.set_len(len + 1);
    }
  }

  /// Puts an edge at index `at`, for which there is room. `first` is what it brings to
  /// the first components.
  fn put_edge(&mut self, at: usize, edge: Loose<'_, P, C, V, A>, first: First<C>) {
    let block = self.ours();
    // SAFETY: I6. There is room for one more behind the edges, which is checked.
    // Nothing here is foreign code, so nobody sees the gap.
    unsafe {
      let len = block.len();
      assert!(at <= len && len < block.room());
      block.add_first(at, first);
      let place = block.edges().add(at);
      if at < len {
        place.copy_to(place.add(1), len - at);
      }
      place.write(edge.into_edge());
      block.set_len(len + 1);
    }
  }

  /// Moves edge `i` out. Its room stays.
  pub(crate) fn take_edge<'a>(&mut self, i: usize, alloc: &'a A) -> Loose<'a, P, C, V, A> {
    let block = self.ours();
    // SAFETY: I6. The edge moves out once, and those behind it close the gap. Nothing
    // here is foreign code.
    unsafe {
      let len = block.len();
      assert!(i < len);
      let place = block.edges().add(i);
      let edge = place.read();
      block.cut_first(i, &edge.label()[0]);
      if i < len - 1 {
        place.add(1).copy_to(place, len - i - 1);
      }
      block.set_len(len - 1);
      Loose {
        edge: ManuallyDrop::new(edge),
        alloc,
      }
    }
  }

  /// Edge `i` takes over the components of `low` and leads to where that has led. `room` is
  /// what [`Edge::room_for`] has made for the two. Gives back what is left: an empty label
  /// with where the edge has led, and the old place of its own label if that has moved.
  #[inline]
  pub(crate) fn join_edge<'a>(
    &mut self,
    i: usize,
    mut low: Loose<'a, P, C, V, A>,
    mut room: Room<'a, C, A>,
  ) -> (Loose<'a, P, C, V, A>, Room<'a, C, A>) {
    let edge = self.edge_mut(i);
    // SAFETY: I5.
    unsafe { Label::join(&mut edge.parts, &mut low.edge.parts, room.as_mut()) };
    // The marks, and then the ends.
    let (mark, low_mark) = (edge.parts.mark(), low.edge.parts.mark());
    edge.parts.set_mark(low_mark);
    low.edge.parts.set_mark(mark);
    mem::swap(&mut edge.end, &mut low.edge.end);
    (low, room)
  }

  /// Takes all edges out. They go with what this gives back, and the node has none
  /// from the moment on when the first one is dropped.
  pub(crate) fn clear_edges(&mut self) -> Cleared<'_, P, C, V, A> {
    Cleared(self)
  }
}

impl<P: Counter, C, V, A: Allocator> Clone for Link<P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    P::raise(self.strong());
    Self {
      block: self.block,
      own: PhantomData,
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Drop for Link<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    if P::lower(self.strong()) {
      // SAFETY: This was the last link, and nobody else is told so.
      unsafe { free(self.block()) }
    }
  }
}

/// The one thing that is different in a copy.
pub(crate) enum Change<'a, P: Counter, C, V, A: Allocator> {
  None,
  /// This edge is not there.
  Cut(usize),
  /// This edge has another one in its place.
  Put(usize, Loose<'a, P, C, V, A>),
  /// There is one edge more, at this index.
  Add(usize, Loose<'a, P, C, V, A>),
}

/// The edges of a node, which loses them when this is dropped.
pub(crate) struct Cleared<'t, P: Counter, C, V, A: Allocator>(&'t mut Link<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Cleared<'_, P, C, V, A> {
  fn drop(&mut self) {
    /// The edges below `len` that are still in the block, although its own length is
    /// 0 already.
    struct Left<P: Counter, C, V, A: Allocator> {
      block: Block<P, C, V, A>,
      len: usize,
    }

    impl<P: Counter, C, V, A: Allocator> Left<P, C, V, A> {
      fn run(&mut self) {
        while let Some(last) = self.len.checked_sub(1) {
          self.len = last;
          // SAFETY: The node does not count the edge any more, and it moves out once,
          // because the length here is lower before it does.
          unsafe {
            drop(Loose {
              edge: ManuallyDrop::new(self.block.edges().add(last).read()),
              alloc: self.block.alloc().as_ref(),
            });
          }
        }
      }
    }

    impl<P: Counter, C, V, A: Allocator> Drop for Left<P, C, V, A> {
      fn drop(&mut self) {
        self.run();
      }
    }

    let block = self.0.ours();
    // SAFETY: I6. A node without edges has an empty table.
    let len = unsafe {
      let len = block.len();
      block.set_len(0);
      if is_byte::<C>() && block.room() > LIST {
        block.table().write([0; BYTES]);
      }
      len
    };
    // If a destructor unwinds, the drop of this goes on with the others.
    Left { block, len }.run();
  }
}

// ------------------------------------------------------------------------- reads

/// A node to read.
pub(crate) struct Node<'a, P: Counter, C, V, A: Allocator> {
  block: HeadPtr<P>,
  own: PhantomData<&'a Link<P, C, V, A>>,
}

impl<P: Counter, C, V, A: Allocator> Clone for Node<'_, P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    *self
  }
}

impl<P: Counter, C, V, A: Allocator> Copy for Node<'_, P, C, V, A> {}

// SAFETY: A `Node` is a shared borrow of a link, and gives no more than that does.
unsafe impl<C, V, A: Allocator> Send for Node<'_, ArcKind, C, V, A> where
  Link<ArcKind, C, V, A>: Sync
{
}
// SAFETY: As above.
unsafe impl<C, V, A: Allocator> Sync for Node<'_, ArcKind, C, V, A> where
  Link<ArcKind, C, V, A>: Sync
{
}

impl<'a, P: Counter, C, V, A: Allocator> Node<'a, P, C, V, A> {
  #[inline]
  fn block(self) -> Block<P, C, V, A> {
    Block(self.block, PhantomData)
  }

  #[inline]
  pub(crate) fn value(self) -> Option<&'a V> {
    let block = self.block();
    // SAFETY: I4. The link behind `'a` lives, and nobody changes a node that is
    // borrowed (I6).
    unsafe { block.has_value().then(|| block.value().as_ref()) }
  }

  #[inline]
  pub(crate) fn edges(self) -> &'a [Edge<P, C, V, A>] {
    let block = self.block();
    // SAFETY: I2, and as above. Where there is an edge there is room.
    unsafe {
      match block.len() {
        0 => &[],
        len => slice::from_raw_parts(block.edges().as_ptr(), len),
      }
    }
  }

  /// Whether it is this very node.
  #[inline]
  pub(crate) fn ptr_eq(self, other: Self) -> bool {
    self.block == other.block
  }

  /// The number of edges.
  #[inline]
  pub(crate) fn len(self) -> usize {
    // SAFETY: As above.
    unsafe { self.block().len() }
  }

  #[inline]
  fn room(self) -> usize {
    // SAFETY: As above.
    unsafe { self.block().room() }
  }

  /// The node behind edge `i`, which leads to one.
  #[inline]
  pub(crate) fn child(self, i: usize) -> Self {
    self.edges()[i].child().expect("a node").node()
  }

  /// The allocator of this trie.
  #[inline]
  pub(crate) fn allocator(self) -> &'a A {
    // SAFETY: Every block has one, and as above.
    unsafe { self.block().alloc().as_ref() }
  }

  /// The search for a component of a key. `Ok`: the edge whose label begins with it.
  /// `Err`: the index that such an edge would have.
  #[inline]
  pub(crate) fn search<K>(self, first: K::Component<'_>) -> Result<usize, usize>
  where
    K: RadixKey<Stored = C> + ?Sized,
  {
    if is_byte::<C>()
      && let Some(byte) = bytes::byte(&K::to_stored(first.clone()))
    {
      return self.search_byte(byte);
    }
    self.search_by(|stored| K::compare(stored, first.clone()))
  }

  /// The search for a stored component. It agrees with [`search`](Self::search),
  /// because `compare` agrees with the order of `Stored`.
  #[inline]
  pub(crate) fn search_owned(self, first: &C) -> Result<usize, usize>
  where
    C: Component,
  {
    match byte(first) {
      Some(byte) => self.search_byte(byte),
      None => self.search_by(|stored| stored.order(first)),
    }
  }

  #[inline]
  fn search_byte(self, byte: u8) -> Result<usize, usize> {
    let block = self.block();
    // SAFETY: The block is alive.
    let (len, room) = unsafe { (block.len(), block.room()) };
    if room == 0 {
      return Err(0);
    }
    if room <= LIST {
      // SAFETY: I3: there is a list, and all of it is initialized.
      let list = unsafe { block.list().as_ref() };
      let i = bytes::find(list, byte);
      if i < len {
        Ok(i)
      } else {
        Err(bytes::rank(list, len, byte))
      }
    } else {
      // SAFETY: I3: there is a table, and all of it is initialized.
      let i = usize::from(unsafe { block.table().as_ref() }[usize::from(byte)]);
      let edge = self.edges().get(i);
      if edge.is_some_and(|edge| bytes::byte(&edge.label()[0]) == Some(byte)) {
        Ok(i)
      } else {
        Err(i)
      }
    }
  }

  #[inline]
  fn search_by(self, mut compare: impl FnMut(&C) -> Ordering) -> Result<usize, usize> {
    if mem::needs_drop::<C>() {
      return self
        .edges()
        .binary_search_by(|edge| compare(&edge.label()[0]));
    }
    let block = self.block();
    // SAFETY: I3: there is one for each edge. In a block without room there is no
    // edge, and its place is aligned and lies in the block or at its end.
    let firsts = unsafe { slice::from_raw_parts(block.firsts().as_ptr(), block.len()) };
    firsts.binary_search_by(compare)
  }

  /// Whether the first components are those of the edges.
  #[cfg(any(test, fuzzing))]
  pub(super) fn index_is_right(self) -> bool
  where
    C: PartialEq,
  {
    let firsts = self.edges().iter().map(|edge| &edge.label()[0]);
    let block = self.block();
    // SAFETY: I3, as in the searches.
    unsafe {
      if !is_byte::<C>() {
        mem::needs_drop::<C>()
          || slice::from_raw_parts(block.firsts().as_ptr(), self.len())
            .iter()
            .eq(firsts)
      } else if block.room() == 0 {
        self.len() == 0
      } else if block.room() <= LIST {
        let list = &block.list().as_ref()[..self.len()];
        list.iter().copied().eq(firsts.filter_map(byte))
      } else {
        let mut there = [0; BYTES];
        for byte in firsts.filter_map(byte) {
          there[usize::from(byte)] += 1;
        }
        let mut below = 0;
        let table = block.table().as_ref().iter().zip(there);
        table.fold(true, |is_right, (rank, there)| {
          let rank = usize::from(*rank) == below;
          below += there;
          is_right && rank
        })
      }
    }
  }
}

// ---------------------------------------------------------------------- teardown

/// Destroys a block that has lost its last link, and every block that loses its
/// last link by that.
///
/// The dying blocks wait in a list, and its links lie in their own count words.
/// So this allocates nothing and takes a constant part of the stack, however deep
/// the trie is.
///
/// Why the count word may be written, and why each block is freed once:
/// 1. Exactly one owner takes a count from 1 to 0, and no link can come up again:
///    a new one needs a living one, and there are no weak ones.
/// 2. That owner sees all that the others did ([`Counter::lower`]). From then on
///    the block is private memory, and nobody reads its word as a count.
/// 3. A block enters the list once, from the hands of that owner, with a whole
///    node. It leaves the list before it is freed.
/// 4. Foreign code runs only while the list is whole: a link is settled before the
///    label of its edge is dropped, and a block that is freed is out of the list. If a
///    destructor unwinds, `Rest::drop` goes on where it stopped. A second one
///    aborts, as everywhere.
/// 5. A value that lets go of another trie starts a list of its own. It cannot
///    meet a block of this one, which has no living link.
///
/// # Safety
///
/// The caller has got `block` from [`Counter::lower`], and uses it for nothing else.
#[inline(never)]
unsafe fn free<P: Counter, C, V, A: Allocator>(block: Block<P, C, V, A>) {
  // SAFETY: Points 1 and 2: the block is ours alone, and its node is whole.
  if unsafe { block.len() } == 0 {
    // Nothing goes with it, so it needs no list.
    return drop(Dead(block));
  }
  // SAFETY: Points 1 and 2.
  unsafe { Word::set_next(&raw mut (*block.0.as_ptr()).word, None) };
  Rest { head: Some(block) }.run();
}

/// The list of dying blocks. The first one is being emptied.
struct Rest<P: Counter, C, V, A: Allocator> {
  head: Option<Block<P, C, V, A>>,
}

impl<P: Counter, C, V, A: Allocator> Rest<P, C, V, A> {
  fn run(&mut self) {
    while let Some(block) = self.head {
      // SAFETY: Point 3: the block is whole and private. Its word, its allocator and
      // its edges are three different places.
      let (word, alloc) = unsafe { (&raw mut (*block.0.as_ptr()).word, block.alloc().as_ref()) };
      // SAFETY: As above. Only blocks with edges get into the list, so there is room.
      let edges = unsafe { block.edges() };
      // SAFETY: As above.
      while let Some(last) = unsafe { block.len() }.checked_sub(1) {
        // The edge stays where it is while its two parts go: moving it would cost more
        // than everything else here.
        // SAFETY: I2, and the node forgets the edge first. So its label goes once, with
        // the guard, and what it leads to once, with `end`.
        let (label, end) = unsafe {
          block.set_len(last);
          let edge = edges.add(last).as_mut();
          let end = edge.take_end();
          (Dying(&mut edge.parts, alloc), end)
        };
        // A plain value needs no drop.
        if let End::Node(link) = end
          && let Some(dead) = link.let_go()
        {
          // SAFETY: Points 1 and 2: the block is ours alone, and its node is whole.
          if unsafe { dead.len() } == 0 {
            drop(Dead(dead));
          } else {
            // Second in the list: the first one stays until it has no edges.
            // SAFETY: Points 1 to 3, and `block` is in the list.
            unsafe {
              Word::set_next(&raw mut (*dead.0.as_ptr()).word, Word::next(word));
              Word::set_next(word, Some(dead.0));
            }
          }
        }
        drop(label);
      }
      // SAFETY: The block is in the list, and so is the next one.
      self.head = unsafe { Word::next(word) }.map(|next| Block(next, PhantomData));
      drop(Dead(block));
    }
  }
}

impl<P: Counter, C, V, A: Allocator> Drop for Rest<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    if self.head.is_some() {
      self.run();
    }
  }
}

/// The label of an edge that is in no node any more, where it lies. It goes with this.
struct Dying<'a, C, A: Allocator>(&'a mut Parts<C>, &'a A);

impl<C, A: Allocator> Drop for Dying<'_, C, A> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: Whoever makes this hands over the parts, with an allocator of the trie
    // (I5).
    unsafe { self.0.destroy(self.1) }
  }
}

/// A block outside the list, without edges. Its drop destroys the value and frees the
/// memory, also when the destructor unwinds.
struct Dead<P: Counter, C, V, A: Allocator>(Block<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Dead<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    let memory = Memory(self.0);
    // SAFETY: Whoever makes a `Dead` hands over a whole block (I4), and nobody looks
    // at the value again.
    unsafe {
      if self.0.has_value() {
        ptr::drop_in_place(self.0.value().as_ptr());
      }
    }
    drop(memory);
  }
}

/// The memory of a block, in which nothing is left but the allocator.
struct Memory<P: Counter, C, V, A: Allocator>(Block<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Memory<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: Whoever makes this hands over the block.
    unsafe { self.0.free() }
  }
}
