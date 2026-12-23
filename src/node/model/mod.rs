//! The trie once more, over a node that is as simple as possible: an `Rc` around a
//! value and a vector of edges, all of it safe code.
//!
//! `trie` is the very same source file. So if the same edits have different results
//! here and in the real trie, the error is in `block.rs`, `label.rs` or `bytes.rs`.

use super::{bytes, count, room};

mod block;
#[path = "../trie/mod.rs"]
#[allow(clippy::duplicate_mod, reason = "that is what this module is for")]
#[allow(
  dead_code,
  unused_imports,
  reason = "the tests need only some of it here"
)]
mod trie;

pub(super) use trie::{Cursor, IterWalk, Root};
