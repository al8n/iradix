//! The single-threaded (`!Send`) face.
//!
//! [`Radix`] counts the links to its nodes without atomics, and is `!Send + !Sync`. It is
//! the right choice when no snapshot ever crosses a thread boundary. For a cross-thread
//! snapshot, use [`crate::sync`], which has the same functions.
//!
//! # Examples
//!
//! ```
//! use iradix::unsync::Radix;
//!
//! let mut trie: Radix<u8, u32> = Radix::new();
//! trie.insert(b"abc", 1);
//! let snapshot = trie.clone();
//! trie.insert(b"abd", 2);
//! assert_eq!(trie.len(), 2);
//! assert_eq!(snapshot.len(), 1); // no edit reaches it
//! ```

use crate::node::RcKind as Kind;

#[path = "../face.rs"]
mod face;

pub use face::*;

#[cfg(test)]
mod tests;
