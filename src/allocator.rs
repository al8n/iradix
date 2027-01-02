//! Which allocators a trie can have.

use core::alloc::Allocator;
use std::{alloc::Global, rc::Rc};

/// An allocator whose clones are the same allocator.
///
/// A trie has a clone of its allocator in every node and in every snapshot, and frees with
/// one of them what another one has given. `Allocator + Clone` does not allow that: the
/// clone of an arena can be another arena.
///
/// **Every allocator can still be used:** `&A` is such an allocator for each `A: Allocator`,
/// and so are `Rc<A>` and `Arc<A>`. It does not matter whether `A` can be cloned, or what a
/// clone of it is. Some types are allocators only by reference, as the `Bump` of bumpalo is:
/// `&A` is such an allocator for them too.
///
/// # Safety
///
/// All clones of an allocator, and clones of clones, are the same allocator: each can free,
/// grow and shrink what another one has given, and such memory stays valid as long as one
/// of them lives. Cloning does not unwind.
///
/// # Examples
///
/// Two versions of a trie in one arena. They borrow it:
///
/// ```
/// use core::{
///   alloc::{AllocError, Allocator, Layout},
///   cell::RefCell,
///   ptr::NonNull,
/// };
/// use iradix::unsync::Radix;
/// use std::alloc::Global;
///
/// /// Frees its blocks all at once, when it goes.
/// #[derive(Default)]
/// struct Arena(RefCell<Vec<(NonNull<u8>, Layout)>>);
///
/// // SAFETY: Every block is one of `Global`, and stays valid until the arena goes.
/// unsafe impl Allocator for Arena {
///   fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
///     let block = Global.allocate(layout)?;
///     self.0.borrow_mut().push((block.cast(), layout));
///     Ok(block)
///   }
///
///   unsafe fn deallocate(&self, _: NonNull<u8>, _: Layout) {}
/// }
///
/// impl Drop for Arena {
///   fn drop(&mut self) {
///     for (block, layout) in self.0.get_mut().drain(..) {
///       // SAFETY: `Global` has given it with this layout, and nobody uses it any more.
///       unsafe { Global.deallocate(block, layout) };
///     }
///   }
/// }
///
/// impl Clone for Arena {
///   /// Another arena, which knows nothing of the blocks of this one.
///   fn clone(&self) -> Self {
///     Self::default()
///   }
/// }
///
/// let arena = Arena::default();
/// let mut trie = Radix::new_in(&arena);
/// trie.insert(b"a", 1);
/// let snapshot = trie.clone();
/// trie.insert(b"ab", 2);
/// assert_eq!((snapshot.len(), trie.len()), (1, 2));
/// ```
///
/// The arena itself is refused, because the trie would have to clone it:
///
/// ```compile_fail,E0277
/// # use core::{
/// #   alloc::{AllocError, Allocator, Layout},
/// #   cell::RefCell,
/// #   ptr::NonNull,
/// # };
/// # use iradix::unsync::Radix;
/// # use std::alloc::Global;
/// # #[derive(Default)]
/// # struct Arena(RefCell<Vec<(NonNull<u8>, Layout)>>);
/// # unsafe impl Allocator for Arena {
/// #   fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
/// #     let block = Global.allocate(layout)?;
/// #     self.0.borrow_mut().push((block.cast(), layout));
/// #     Ok(block)
/// #   }
/// #   unsafe fn deallocate(&self, _: NonNull<u8>, _: Layout) {}
/// # }
/// # impl Clone for Arena {
/// #   fn clone(&self) -> Self {
/// #     Self::default()
/// #   }
/// # }
/// let trie = Radix::<u8, u32, _>::new_in(Arena::default());
/// ```
// A later breaking release puts `core::alloc::AllocatorClone` in place of this trait.
pub unsafe trait SharedAllocator: Allocator + Clone {}

// The quotations are from the documentation of `Allocator`, "Equivalent allocators".

// SAFETY: "All `Global` allocator instances are equivalent with each other."
unsafe impl SharedAllocator for Global {}

// SAFETY: "All `System` allocator instances are equivalent with each other."
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
unsafe impl SharedAllocator for std::alloc::System {}

// SAFETY: A clone of a shared reference is a copy, which nobody can tell from the reference
// itself after a move, and "Moving [...] an allocator does not change what the allocator is
// equivalent to." This asks nothing of `A`, which need not be an allocator.
unsafe impl<'a, A: ?Sized> SharedAllocator for &'a A where &'a A: Allocator {}

// SAFETY: "A `Box`, `Rc`, or `Arc` containing an allocator is equivalent to the allocator
// inside." Clones have the same one inside, and it stays until the last of them goes.
unsafe impl<A: Allocator + ?Sized> SharedAllocator for Rc<A> {}

// SAFETY: As for `Rc`.
#[cfg(target_has_atomic = "ptr")]
unsafe impl<A: Allocator + ?Sized> SharedAllocator for std::sync::Arc<A> {}
