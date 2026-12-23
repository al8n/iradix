//! Links to nodes: strong counts only. A block holds its allocator, so a link
//! stays one word even when the allocator carries state.

use core::{
  alloc::{Allocator, Layout},
  cell::Cell,
  mem::ManuallyDrop,
  ops::Deref,
  ptr::{self, NonNull},
};
use std::alloc::handle_alloc_error;

#[cfg(not(all(test, loom)))]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(all(test, loom))]
use loom::{
  cell::UnsafeCell,
  sync::atomic::{AtomicUsize, Ordering},
};

use super::Node;

/// How the links to a node are counted.
pub(crate) trait Counter {
  type Count;

  /// The count of a node with one link.
  fn one() -> Self::Count;

  /// The number of links. Whoever reads 1 also sees all that earlier owners did.
  fn get(count: &Self::Count) -> usize;

  /// Adds a link. Aborts at `isize::MAX`.
  fn raise(count: &Self::Count);

  /// Takes a link away. `true` for the last owner, who then also sees all that
  /// the other owners did.
  fn lower(count: &Self::Count) -> bool;

  /// Fails the Loom model if another thread can still reach the count.
  #[cfg(all(test, loom))]
  fn assert_alone(count: &mut Self::Count);
}

pub(crate) struct ArcKind;
pub(crate) struct RcKind;

// A panic cannot unwind across this ABI, including in alloc-only builds.
#[cold]
extern "C" fn abort_refcount_overflow() -> ! {
  panic!("reference count overflow");
}

impl Counter for ArcKind {
  type Count = AtomicUsize;

  #[inline]
  fn one() -> AtomicUsize {
    AtomicUsize::new(1)
  }

  #[inline]
  fn get(count: &AtomicUsize) -> usize {
    count.load(Ordering::Acquire)
  }

  #[inline]
  fn raise(count: &AtomicUsize) {
    let old = count.fetch_add(1, Ordering::Relaxed);
    if old >= isize::MAX as usize {
      abort_refcount_overflow();
    }
  }

  #[inline]
  fn lower(count: &AtomicUsize) -> bool {
    if count.fetch_sub(1, Ordering::Release) != 1 {
      return false;
    }
    // Synchronize with prior owners' releases through the same atomic.
    let _ = count.load(Ordering::Acquire);
    true
  }

  #[cfg(all(test, loom))]
  fn assert_alone(count: &mut AtomicUsize) {
    count.with_mut(|_| {});
  }
}

impl Counter for RcKind {
  type Count = Cell<usize>;

  #[inline]
  fn one() -> Cell<usize> {
    Cell::new(1)
  }

  #[inline]
  fn get(count: &Cell<usize>) -> usize {
    count.get()
  }

  #[inline]
  fn raise(count: &Cell<usize>) {
    let old = count.get();
    if old >= isize::MAX as usize {
      abort_refcount_overflow();
    }
    count.set(old + 1);
  }

  #[inline]
  fn lower(count: &Cell<usize>) -> bool {
    let left = count.get() - 1;
    count.set(left);
    left == 0
  }

  #[cfg(all(test, loom))]
  fn assert_alone(_: &mut Cell<usize>) {}
}

struct Block<P: Counter, C, V, A: Allocator> {
  word: Word<P, C, V, A>,
  alloc: A,
  node: Node<P, C, V, A>,
}

type BlockPtr<P, C, V, A> = NonNull<Block<P, C, V, A>>;

/// The number of links while the node lives. Once the last link is gone, the
/// next block in the list of [`Rest`].
#[cfg(not(all(test, loom)))]
union Word<P: Counter, C, V, A: Allocator> {
  count: ManuallyDrop<P::Count>,
  next: Option<BlockPtr<P, C, V, A>>,
}

#[cfg(not(all(test, loom)))]
impl<P: Counter, C, V, A: Allocator> Word<P, C, V, A> {
  #[inline]
  fn new() -> Self {
    Self {
      count: ManuallyDrop::new(P::one()),
    }
  }

  // SAFETY: The caller knows that the word holds the link of the list.
  #[inline]
  unsafe fn next(this: *const Self) -> Option<BlockPtr<P, C, V, A>> {
    // SAFETY: By the contract above.
    unsafe { (*this).next }
  }

  // SAFETY: The caller owns the word, and nobody reads it as a count any more.
  #[inline]
  unsafe fn set_next(this: *mut Self, next: Option<BlockPtr<P, C, V, A>>) {
    // SAFETY: By the contract above.
    unsafe { (*this).next = next }
  }
}

/// Loom's atomics are not one word, so the two lie side by side here. Writing
/// `next` still fails the model while another thread can reach the count.
#[cfg(all(test, loom))]
struct Word<P: Counter, C, V, A: Allocator> {
  count: P::Count,
  next: UnsafeCell<Option<BlockPtr<P, C, V, A>>>,
}

#[cfg(all(test, loom))]
impl<P: Counter, C, V, A: Allocator> Word<P, C, V, A> {
  fn new() -> Self {
    Self {
      count: P::one(),
      next: UnsafeCell::new(None),
    }
  }

  // SAFETY: The caller owns the word.
  unsafe fn next(this: *const Self) -> Option<BlockPtr<P, C, V, A>> {
    // SAFETY: By the contract above. Loom checks it.
    unsafe { (&(*this).next).with(|next| *next) }
  }

  // SAFETY: The caller owns the word.
  unsafe fn set_next(this: *mut Self, next: Option<BlockPtr<P, C, V, A>>) {
    // SAFETY: By the contract above. Loom checks it.
    unsafe {
      P::assert_alone(&mut (*this).count);
      (&(*this).next).with_mut(|slot| *slot = next);
    }
  }
}

/// An owner of a node. Clones share the node, and the last one to go frees it.
#[repr(transparent)]
pub(crate) struct Link<P: Counter, C, V, A: Allocator> {
  // As the allocator gave it, so it may reach the whole block.
  ptr: BlockPtr<P, C, V, A>,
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
  pub(crate) fn new_in(node: Node<P, C, V, A>, alloc: A) -> Self {
    let layout = Layout::new::<Block<P, C, V, A>>();
    let ptr = alloc
      .allocate(layout)
      .unwrap_or_else(|_| handle_alloc_error(layout))
      .cast::<Block<P, C, V, A>>();
    // SAFETY: The count makes the layout nonzero. We own the entire aligned
    // block and initialize all fields before there is a link to it.
    unsafe {
      ptr.write(Block {
        word: Word::new(),
        alloc,
        node,
      });
    }
    Self { ptr }
  }

  #[inline]
  fn strong(&self) -> &P::Count {
    // SAFETY: While there is a link, the word is a count. Borrow only this
    // field, so another owner's last decrement can end before the node changes.
    unsafe { &(*self.ptr.as_ptr()).word.count }
  }

  /// Whether this is the only link. `false` can be out of date at once, when
  /// another owner lets go. `true` stays true until `self` is cloned.
  #[inline]
  pub(crate) fn is_ours(&self) -> bool {
    P::get(self.strong()) == 1
  }

  #[inline]
  pub(crate) fn get_mut(&mut self) -> Option<&mut Node<P, C, V, A>> {
    if !self.is_ours() {
      return None;
    }
    // SAFETY: No weak links can create new owners. The sole link is borrowed
    // exclusively and the count observes prior owners' releases.
    Some(unsafe { &mut (*self.ptr.as_ptr()).node })
  }

  #[inline]
  pub(crate) fn make_mut_in(&mut self, alloc: &A) -> &mut Node<P, C, V, A>
  where
    C: Clone,
    V: Clone,
    A: Clone,
  {
    if !self.is_ours() {
      let copy = (**self).clone();
      *self = Self::new_in(copy, alloc.clone());
    }
    // SAFETY: Either the uniqueness check succeeded or we just created the only
    // link to a fresh block.
    unsafe { &mut (*self.ptr.as_ptr()).node }
  }

  #[inline]
  pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
    self.ptr == other.ptr
  }

  #[cfg(test)]
  pub(crate) fn strong_count(&self) -> usize {
    P::get(self.strong())
  }

  /// Gives up the link. The last owner gets the block and has to free it.
  #[inline]
  fn let_go(self) -> Option<BlockPtr<P, C, V, A>> {
    let link = ManuallyDrop::new(self);
    P::lower(link.strong()).then_some(link.ptr)
  }
}

impl<P: Counter, C, V, A: Allocator> Deref for Link<P, C, V, A> {
  type Target = Node<P, C, V, A>;

  #[inline]
  fn deref(&self) -> &Node<P, C, V, A> {
    // SAFETY: This owner keeps the node alive and prevents exclusive access.
    unsafe { &(*self.ptr.as_ptr()).node }
  }
}

impl<P: Counter, C, V, A: Allocator> Clone for Link<P, C, V, A> {
  #[inline]
  fn clone(&self) -> Self {
    P::raise(self.strong());
    Self { ptr: self.ptr }
  }
}

impl<P: Counter, C, V, A: Allocator> Drop for Link<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    if P::lower(self.strong()) {
      // SAFETY: This was the last link, and nobody else is told so.
      unsafe { free(self.ptr) }
    }
  }
}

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
/// 4. User code runs only while the list is whole: a child is settled before its
///    label is dropped, and a block that is freed is out of the list. If a
///    destructor unwinds, `Rest::drop` goes on where it stopped. A second one
///    aborts, as everywhere.
/// 5. A value that lets go of another trie starts a list of its own. It cannot
///    meet a block of this one, which has no living link.
///
/// # Safety
///
/// The caller has got `block` from [`Counter::lower`], and uses it for nothing else.
#[inline(never)]
unsafe fn free<P: Counter, C, V, A: Allocator>(block: BlockPtr<P, C, V, A>) {
  // SAFETY: Points 1 and 2: the block is ours alone, and its node is whole.
  if unsafe { &(*block.as_ptr()).node }.children.is_empty() {
    // Nothing goes with it, so it needs no list.
    return drop(Dead(block));
  }
  // SAFETY: Points 1 and 2.
  unsafe { Word::set_next(&raw mut (*block.as_ptr()).word, None) };
  Rest { head: Some(block) }.run();
}

/// The list of dying blocks. The first one is being emptied.
struct Rest<P: Counter, C, V, A: Allocator> {
  head: Option<BlockPtr<P, C, V, A>>,
}

impl<P: Counter, C, V, A: Allocator> Rest<P, C, V, A> {
  fn run(&mut self) {
    while let Some(block) = self.head {
      // SAFETY: Point 3. The word is another field and is reached through `block`
      // only, so it may be written while this borrow lives.
      let (word, node) = unsafe { (&raw mut (*block.as_ptr()).word, &mut (*block.as_ptr()).node) };
      while let Some(last) = node.children.len().checked_sub(1) {
        // The edge stays where it is while its two parts go: moving it would cost more
        // than everything else here.
        // SAFETY: It is the last edge, and the vector forgets it first. So its label goes
        // once, with the guard, and its link once, with `child`.
        let (label, child) = unsafe {
          let edge = node.children.as_mut_ptr().add(last);
          node.children.set_len(last);
          (
            InPlace(&raw mut (*edge).label),
            ptr::read(&raw const (*edge).child),
          )
        };
        if let Some(dead) = child.let_go() {
          // SAFETY: Points 1 and 2: the block is ours alone, and its node is whole.
          let is_leaf = unsafe { &(*dead.as_ptr()).node }.children.is_empty();
          if is_leaf {
            drop(Dead(dead));
          } else {
            // Second in the list: the first one stays until it has no edges.
            // SAFETY: Points 1 to 3, and `block` is in the list.
            unsafe {
              Word::set_next(&raw mut (*dead.as_ptr()).word, Word::next(word));
              Word::set_next(word, Some(dead));
            }
          }
        }
        drop(label);
      }
      // SAFETY: The block is in the list.
      self.head = unsafe { Word::next(word) };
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

/// Drops what lies there, also when something else unwinds.
struct InPlace<T>(*mut T);

impl<T> Drop for InPlace<T> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: Whoever makes this hands over what the pointer leads to.
    unsafe { ptr::drop_in_place(self.0) }
  }
}

/// A block outside the list, whose node has no edges. Its drop destroys the rest
/// of the node and frees the memory, also when a destructor unwinds.
struct Dead<P: Counter, C, V, A: Allocator>(BlockPtr<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Dead<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    let _memory = Memory(self.0);
    // SAFETY: Whoever makes a `Dead` hands over the block with a whole node.
    // Without edges this does not go down the trie.
    unsafe { ptr::drop_in_place(&raw mut (*self.0.as_ptr()).node) }
  }
}

/// The memory of a block whose node is gone, with the allocator still in it.
struct Memory<P: Counter, C, V, A: Allocator>(BlockPtr<P, C, V, A>);

impl<P: Counter, C, V, A: Allocator> Drop for Memory<P, C, V, A> {
  #[inline]
  fn drop(&mut self) {
    // SAFETY: Whoever makes this hands over the block, and this is the end of it.
    unsafe {
      if size_of::<A>() <= 2 * size_of::<usize>() {
        deallocate(self.0);
      } else {
        deallocate_apart(self.0);
      }
    }
  }
}

/// Frees a block in which nothing is left but the allocator.
///
/// # Safety
///
/// The block belongs to the caller, who does not use it any more.
#[inline(always)]
unsafe fn deallocate<P: Counter, C, V, A: Allocator>(block: BlockPtr<P, C, V, A>) {
  // SAFETY: By the contract. The allocator moves out once, so that it stays valid while
  // it frees the block with its original layout.
  unsafe {
    let alloc = ptr::read(&raw const (*block.as_ptr()).alloc);
    alloc.deallocate(block.cast(), Layout::new::<Block<P, C, V, A>>());
  }
}

/// [`deallocate`] for a large allocator, which stays out of the frames above.
///
/// # Safety
///
/// As there.
#[inline(never)]
unsafe fn deallocate_apart<P: Counter, C, V, A: Allocator>(block: BlockPtr<P, C, V, A>) {
  // SAFETY: By the contract.
  unsafe { deallocate(block) }
}

#[test]
#[cfg_attr(miri, ignore = "requires a subprocess to observe an abort")]
fn arc_clone_refcount_ceiling() {
  const CHILD: &str = "IRADIX_TEST_ARC_OVERFLOW";
  let alloc = std::alloc::Global;
  let owner = Link::<ArcKind, u8, (), _>::new_in(Node::leaf((), &alloc), alloc);
  let ceiling = isize::MAX as usize;
  if std::env::var_os(CHILD).is_some() {
    owner.strong().store(ceiling, Ordering::Relaxed);
    drop(owner.clone());
    owner.strong().store(1, Ordering::Relaxed);
    return;
  }

  // The last legal increment succeeds. Restore the real count before drop.
  owner.strong().store(ceiling - 1, Ordering::Relaxed);
  let last = owner.clone();
  assert_eq!(last.strong_count(), ceiling);
  owner.strong().store(2, Ordering::Relaxed);
  drop((last, owner));

  // The overflow handler cannot unwind through its C ABI.
  let output = std::process::Command::new(std::env::current_exe().unwrap())
    .args([
      "--exact",
      "node::ptr::arc_clone_refcount_ceiling",
      "--nocapture",
    ])
    .env(CHILD, "1")
    .output()
    .unwrap();
  assert!(!output.status.success());
  assert!(String::from_utf8_lossy(&output.stderr).contains("reference count overflow"));
}
