#![doc = include_str!("../README.md")]
#![cfg_attr(all(not(feature = "std"), not(test)), no_std)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(docsrs, allow(unused_attributes))]
#![deny(missing_docs)]

// The `alloc`-as-`std` alias lets genuine-heap `std::` paths compile unchanged
// under no_std+alloc. Suppressed under `test`, where the real `std` is linked.
#[cfg(all(not(feature = "std"), feature = "alloc", not(test)))]
extern crate alloc as std;

#[cfg(any(feature = "std", test))]
extern crate std;

mod allocator;
mod key;

// Both public tries share the allocator-aware copy-on-write implementation.
mod node;

/// Edits for the fuzzer, on this trie and on a model of it.
#[cfg(fuzzing)]
#[doc(hidden)]
pub use node::side_by_side;

mod scratch;
pub mod sync;
pub mod unsync;

pub use allocator::SharedAllocator;
pub use key::{BorrowedKey, BorrowedKeyIter, Component, RadixKey, Utf8};
pub use scratch::Scratch;
