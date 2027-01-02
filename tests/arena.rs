//! Tries in an arena whose clone is another arena. No trie can have such an allocator
//! itself, but each can have a reference to it, or an `Rc` or an `Arc` around it.

use core::{
  alloc::{AllocError, Allocator, Layout},
  array,
  fmt::Debug,
  marker::PhantomData,
  ptr::NonNull,
  sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};
use std::{
  alloc::Global,
  collections::BTreeMap,
  rc::Rc,
  sync::{Arc, Mutex},
  thread,
};

use iradix::{SharedAllocator, sync, unsync};

/// Knows every block that it has given, and takes no other one back.
#[derive(Default)]
struct Arena {
  /// The layouts of the blocks that are out, by their addresses.
  out: Mutex<BTreeMap<usize, Layout>>,
  log: Arc<Log>,
}

/// What an arena has done. It is still there when the arena is gone.
#[derive(Default)]
struct Log {
  given: AtomicUsize,
  taken_back: AtomicUsize,
  /// The blocks that this arena has not given, or not with their layout.
  refused: AtomicUsize,
  clones: AtomicUsize,
  is_closed: AtomicBool,
}

impl Log {
  /// The arena has got back exactly what it has given, and there was never another one.
  fn assert_balanced(&self) {
    let read = |number: &AtomicUsize| number.load(Relaxed);
    let given = read(&self.given);
    assert!(given > 0);
    assert_eq!((read(&self.taken_back), read(&self.refused)), (given, 0));
    assert_eq!(read(&self.clones), 0);
  }

  fn is_closed(&self) -> bool {
    self.is_closed.load(Relaxed)
  }
}

impl Clone for Arena {
  /// Another arena, which has given none of the blocks of this one.
  fn clone(&self) -> Self {
    self.log.clones.fetch_add(1, Relaxed);
    Self::default()
  }
}

impl Drop for Arena {
  fn drop(&mut self) {
    self.log.is_closed.store(true, Relaxed);
  }
}

// SAFETY: The blocks are those of Global, and stay valid until they come back.
unsafe impl Allocator for Arena {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    let block = Global.allocate(layout)?;
    let address = block.cast::<u8>().addr().get();
    self.out.lock().unwrap().insert(address, layout);
    self.log.given.fetch_add(1, Relaxed);
    Ok(block)
  }

  unsafe fn deallocate(&self, block: NonNull<u8>, layout: Layout) {
    let address = block.addr().get();
    let mut out = self.out.lock().unwrap();
    if out.get(&address) != Some(&layout) {
      self.log.refused.fetch_add(1, Relaxed);
      return;
    }
    out.remove(&address);
    self.log.taken_back.fetch_add(1, Relaxed);
    // SAFETY: This arena has got the block from Global with this layout.
    unsafe { Global.deallocate(block, layout) };
  }
}

/// An arena that is an allocator only by reference: the type itself is none.
#[derive(Default)]
struct ByReference(Arena);

// SAFETY: The blocks are those of the arena inside.
unsafe impl Allocator for &ByReference {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    self.0.allocate(layout)
  }

  unsafe fn deallocate(&self, block: NonNull<u8>, layout: Layout) {
    // SAFETY: By the contract of this function, and the block is one of the arena inside.
    unsafe { self.0.deallocate(block, layout) };
  }
}

// A satisfied bound selects the inherent constant in preference to that of the trait.
struct Is<T>(PhantomData<T>);

trait Fallback {
  const SHARED: bool = false;
}

impl<T> Fallback for Is<T> {}

impl<T: SharedAllocator> Is<T> {
  const SHARED: bool = true;
}

const _: () = {
  assert!(Is::<Global>::SHARED);
  #[cfg(feature = "std")]
  assert!(Is::<std::alloc::System>::SHARED);
  assert!(Is::<&Arena>::SHARED && Is::<Rc<Arena>>::SHARED && Is::<Arc<Arena>>::SHARED);
  assert!(Is::<&dyn Allocator>::SHARED);
  assert!(Is::<&ByReference>::SHARED && !Is::<ByReference>::SHARED);
  assert!(Is::<Rc<dyn Allocator>>::SHARED && Is::<Arc<dyn Allocator>>::SHARED);
  // These have clones too, but in other arenas.
  assert!(!Is::<Arena>::SHARED && !Is::<Box<Arena>>::SHARED);
};

type Trie<V, A> = unsync::Radix<u8, V, A>;

/// The value of key `i` is made of `i`.
trait Value: From<usize> + Clone + PartialEq + Debug {}

impl Value for usize {}
impl Value for Box<usize> {}

const KEYS: usize = 5;

/// The first four are nested in each other, and the last one leaves their way between two of
/// them. Most labels between them are too long for an edge and have a buffer.
fn key(i: usize) -> Vec<u8> {
  let long = b"abcdefghijklmnopqrstuvwxyz".repeat(4);
  match i {
    4 => [&long[..50], b"and another end that is long too"].concat(),
    _ => long[..20 * (i + 1)].to_vec(),
  }
}

/// Some orders of the keys: from each of them on, with each step. All keys are in each order,
/// because their number is a prime.
fn orders() -> impl Iterator<Item = [usize; KEYS]> {
  let orders = (0..KEYS)
    .flat_map(|first| (1..KEYS).map(move |step| array::from_fn(|i| (first + i * step) % KEYS)));
  orders.step_by(if cfg!(miri) { 7 } else { 1 })
}

/// Puts all keys in, which splits labels. With `shares` there is a snapshot before each
/// edit, so that the edit copies them.
fn fill<V: Value, A: SharedAllocator>(trie: &mut Trie<V, A>, order: [usize; KEYS], shares: bool) {
  let mut snapshots = Vec::new();
  for i in order {
    snapshots.extend(shares.then(|| trie.clone()));
    assert_eq!(trie.insert(&key(i), V::from(i)), None);
  }
  assert_eq!(trie.len(), KEYS);
  assert!(snapshots.iter().map(Trie::len).eq(0..snapshots.len()));
}

/// Takes all keys out again, which joins labels.
fn empty<V: Value, A: SharedAllocator>(trie: &mut Trie<V, A>, order: [usize; KEYS], shares: bool) {
  let mut snapshots = Vec::new();
  for i in order {
    snapshots.extend(shares.then(|| trie.clone()));
    assert_eq!(trie.remove(&key(i)), Some(V::from(i)));
  }
  assert!(trie.is_empty());
  let lens = (1..=KEYS).rev().take(snapshots.len());
  assert!(snapshots.iter().map(Trie::len).eq(lens));
}

fn check_two_arenas<V: Value>() {
  let arenas = [Arena::default(), Arena::default()];
  let mut tries = arenas.each_ref().map(Trie::<V, _>::new_in);
  for way_in in orders() {
    for way_out in orders() {
      for shares in [false, true] {
        for trie in &mut tries {
          fill(trie, way_in, shares);
        }
        for trie in &mut tries {
          empty(trie, way_out, shares);
        }
      }
    }
    // Whole subtrees, with and without a snapshot that keeps them.
    for shares in [false, true] {
      for trie in &mut tries {
        fill(trie, way_in, shares);
        let snapshot = shares.then(|| trie.clone());
        assert_eq!(trie.remove_descendants(&key(0)), KEYS - 1);
        assert_eq!(trie.delete_prefix(&key(0)), 1);
        assert!(snapshot.is_none_or(|snapshot| snapshot.len() == KEYS));
      }
    }
  }
  // They go with all their entries.
  for trie in &mut tries {
    fill(trie, [0, 1, 2, 3, 4], false);
  }
  drop(tries);
  for arena in &arenas {
    arena.log.assert_balanced();
  }
}

#[test]
fn every_arena_gets_back_what_it_has_given() {
  check_two_arenas::<usize>();
  check_two_arenas::<Box<usize>>();
}

#[test]
fn a_trie_keeps_its_arena() {
  let arena = Rc::new(Arena::default());
  let log = arena.log.clone();
  let mut trie = Trie::<Box<usize>, _>::new_in(arena.clone());
  fill(&mut trie, [3, 1, 4, 0, 2], false);
  // The first handle goes, and then the version that has asked for all these blocks.
  drop(arena);
  let mut other = trie.clone();
  drop(trie);
  empty(&mut other, [1, 4, 0, 3, 2], false);
  fill(&mut other, [0, 2, 4, 1, 3], true);
  assert!(!log.is_closed());
  drop(other);
  assert!(log.is_closed());
  log.assert_balanced();
}

#[test]
fn a_type_can_be_an_allocator_only_by_reference() {
  let arena = ByReference::default();
  let mut trie = Trie::<Box<usize>, _>::new_in(&arena);
  for shares in [false, true] {
    fill(&mut trie, [3, 1, 4, 0, 2], shares);
    let mut other = trie.clone();
    empty(&mut trie, [0, 1, 2, 3, 4], shares);
    empty(&mut other, [4, 2, 0, 3, 1], shares);
  }
  drop(trie);
  arena.0.log.assert_balanced();
}

/// Two versions in two threads. Each of them copies and frees what they have in common.
#[test]
fn threads_share_an_arena() {
  let arena = Arena::default();
  let log = arena.log.clone();
  let mut txn = sync::Radix::<u8, Box<usize>, _>::new_in(Arc::new(arena)).txn();
  for i in 0..KEYS {
    assert_eq!(txn.insert(&key(i), Box::new(i)), None);
  }
  let one = txn.commit();
  let other = one.clone();
  thread::scope(|scope| {
    for version in [one, other] {
      scope.spawn(move || {
        let mut txn = version.txn();
        for i in 0..KEYS {
          assert_eq!(txn.remove(&key(i)), Some(Box::new(i)));
        }
        assert_eq!((txn.commit().len(), version.len()), (0, KEYS));
      });
    }
  });
  assert!(log.is_closed());
  log.assert_balanced();
}

#[test]
fn shared_allocator_dyn_and_system_impls() {
  // `&dyn Allocator`
  let arena = Arena::default();
  {
    let dyn_ref: &dyn Allocator = &arena;
    let mut trie = unsync::Radix::<u8, Box<usize>, _>::new_in(dyn_ref);
    fill(&mut trie, [0, 1, 2, 3, 4], true);
    let snap = trie.clone();
    empty(&mut trie, [4, 3, 2, 1, 0], true);
    assert_eq!(snap.len(), KEYS);
  }
  arena.log.assert_balanced();

  // `Rc<dyn Allocator>`
  let arena = Rc::new(Arena::default());
  let log = arena.log.clone();
  {
    let dyn_rc: Rc<dyn Allocator> = arena;
    let mut trie = unsync::Radix::<u8, Box<usize>, _>::new_in(dyn_rc);
    fill(&mut trie, [2, 0, 4, 1, 3], true);
    let drained = trie.drain_prefix(&key(0)[..10]);
    assert_eq!(drained.len(), KEYS);
  }
  assert!(log.is_closed());
  log.assert_balanced();

  // `Arc<dyn Allocator + Send + Sync>` across threads
  let arena = Arc::new(Arena::default());
  let log = arena.log.clone();
  {
    let dyn_arc: Arc<dyn Allocator + Send + Sync> = arena;
    let mut txn = sync::Radix::<u8, Box<usize>, _>::new_in(dyn_arc).txn();
    for i in 0..KEYS {
      assert_eq!(txn.insert(&key(i), Box::new(i)), None);
    }
    let tree = txn.commit();
    let other = tree.clone();
    thread::scope(|scope| {
      scope.spawn(move || {
        for i in 0..KEYS {
          assert_eq!(other.get(&key(i)), Some(&Box::new(i)));
        }
      });
    });
  }
  assert!(log.is_closed());
  log.assert_balanced();

  // Owned `std::alloc::System` directly (not via `&System`).
  #[cfg(feature = "std")]
  {
    let mut local = unsync::Radix::<u8, usize, _>::new_in(std::alloc::System);
    fill(&mut local, [0, 2, 4, 1, 3], true);
    empty(&mut local, [1, 3, 0, 2, 4], false);

    let mut txn = sync::Radix::<u8, usize, _>::new_in(std::alloc::System).txn();
    for i in 0..KEYS {
      txn.insert(&key(i), i);
    }
    let tree = txn.commit();
    assert_eq!(tree.len(), KEYS);
  }
}
