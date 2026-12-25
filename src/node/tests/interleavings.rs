//! Every order in which two threads can reach the same nodes.
//!
//! `RUSTFLAGS="--cfg loom" cargo test --release --lib interleavings`

use crate::{
  SharedAllocator,
  sync::{Radix, Txn},
};
use core::{
  alloc::{AllocError, Allocator, Layout},
  ptr::NonNull,
};
use std::{
  alloc::Global,
  sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
  },
  vec::Vec,
};

/// Counts its living blocks where Loom does not see it.
#[derive(Clone, Default)]
struct Live(Arc<AtomicUsize>);

impl Live {
  fn assert_none(&self) {
    assert_eq!(self.0.load(SeqCst), 0);
  }
}

// SAFETY: All requests go to Global with the original pointer and layout.
unsafe impl Allocator for Live {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    let block = Global.allocate(layout)?;
    self.0.fetch_add(1, SeqCst);
    Ok(block)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: This is a live allocation returned by Global above.
    unsafe { Global.deallocate(ptr, layout) };
    self.0.fetch_sub(1, SeqCst);
  }
}

// SAFETY: All clones go to Global.
unsafe impl SharedAllocator for Live {}

/// The node at "a" has a value and two children.
fn sample(live: &Live) -> Radix<u8, u32, Live> {
  let mut txn = Radix::new_in(live.clone()).txn();
  for (key, value) in [(b"a".as_slice(), 1), (b"ab", 2), (b"ac", 3), (b"b", 4)] {
    txn.insert(key, value);
  }
  txn.commit()
}

#[test]
fn two_owners_let_go() {
  loom::model(|| {
    let live = Live::default();
    let one = sample(&live);
    let two = one.clone();
    let thread = loom::thread::spawn(move || drop(two));
    drop(one);
    thread.join().unwrap();
    live.assert_none();
  });
}

#[test]
fn two_versions_with_common_nodes_let_go() {
  loom::model(|| {
    let live = Live::default();
    let old = sample(&live);
    let mut txn = old.txn();
    txn.insert(b"b".as_slice(), 5);
    let new = txn.commit();
    let thread = loom::thread::spawn(move || drop(old));
    drop(new);
    thread.join().unwrap();
    live.assert_none();
  });
}

type Edit = fn(&mut Txn<u8, u32, Live>);

/// Edits a node while the last snapshot that shares it goes away: the node can
/// turn from shared to unique at any moment.
fn check(edit: Edit, expected: &'static [(&'static [u8], u32)]) {
  loom::model(move || {
    let live = Live::default();
    let snapshot = sample(&live);
    let mut txn = snapshot.txn();
    // The root is the transaction's own from here on, the node at "a" is shared.
    txn.insert(b"b".as_slice(), 5);
    let thread = loom::thread::spawn(move || drop(snapshot));
    edit(&mut txn);
    thread.join().unwrap();

    let trie = txn.commit();
    assert_eq!(trie.len(), expected.len());
    let found: Vec<_> = trie.iter().map(|(key, value)| (key, *value)).collect();
    assert!(
      found
        .iter()
        .map(|(key, value)| (key.as_slice(), *value))
        .eq(expected.iter().copied())
    );
    drop((found, trie));
    live.assert_none();
  });
}

#[test]
fn a_value_is_removed() {
  check(
    |txn| assert_eq!(txn.remove(b"a".as_slice()), Some(1)),
    &[(b"ab", 2), (b"ac", 3), (b"b", 5)],
  );
}

#[test]
fn a_leaf_is_removed() {
  check(
    |txn| assert_eq!(txn.remove(b"ab".as_slice()), Some(2)),
    &[(b"a", 1), (b"ac", 3), (b"b", 5)],
  );
}

#[test]
fn a_value_is_changed_or_taken() {
  check(
    |txn| txn.upsert_with(b"a".as_slice(), |value| value.map(|value| value + 10)),
    &[(b"a", 11), (b"ab", 2), (b"ac", 3), (b"b", 5)],
  );
  check(
    |txn| txn.upsert_with(b"a".as_slice(), |_| None),
    &[(b"ab", 2), (b"ac", 3), (b"b", 5)],
  );
}

#[test]
fn a_key_is_inserted_below() {
  check(
    |txn| assert_eq!(txn.insert(b"abd".as_slice(), 6), None),
    &[(b"a", 1), (b"ab", 2), (b"abd", 6), (b"ac", 3), (b"b", 5)],
  );
}

#[test]
fn a_subtree_is_removed() {
  check(
    |txn| assert_eq!(txn.delete_prefix(b"a".as_slice()), 3),
    &[(b"b", 5)],
  );
  check(
    |txn| assert_eq!(txn.remove_descendants(b"a".as_slice()), 2),
    &[(b"a", 1), (b"b", 5)],
  );
}
