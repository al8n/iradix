//! The persistent trie that both faces share.
//!
//! The kind of the count selects atomic or single-threaded ownership, and the root
//! supplies the allocator for all nodes, labels, traversal stacks and returned
//! buffers.
//!
//! | file | what is in it |
//! |---|---|
//! | `block.rs` | a node in one block, and the links to it; nothing else knows how a node is built |
//! | `label.rs` | the components of an edge |
//! | `bytes.rs` | the search in a list of bytes, and which types are bytes |
//! | `count.rs` | the number of links to a node |
//! | `room.rs` | what happens when the allocator is full |
//! | `trie/` | the reads, the cursors and the edits |
//! | `model/`, `side_by_side.rs` | the same trie over a simple node, and tests that compare the two |

mod block;
mod bytes;
mod count;
mod label;
#[cfg(any(test, fuzzing))]
mod model;
mod room;
#[cfg(any(test, fuzzing))]
pub mod side_by_side;
#[cfg(test)]
mod tests;
mod trie;

#[cfg(test)]
pub(crate) use block::Link;
pub(crate) use count::{ArcKind, RcKind};
pub(crate) use room::or_abort;
pub(crate) use trie::{
  DebugIter, ExactRevValueIter, ExactValueIter, IterWalk, RangeIter, RevRangeIter, RevValueIter,
  Root, SliceIter, SliceWalk, ValueIter, collect_in, materialize_bound,
};
