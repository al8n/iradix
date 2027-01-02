//! Edits that fail at any of their steps, snapshots that go away in the middle of
//! one, and key types that lie.

use super::walk;
use crate::{
  Component, RadixKey, SharedAllocator,
  node::{
    ArcKind, Cursor, IterWalk, Link, RcKind, Root, block::Edge, bytes::is_plain, count::Counter,
    room::NoRoom,
  },
};
use core::{
  alloc::{AllocError, Allocator, Layout},
  cell::{Cell, RefCell},
  cmp::Ordering,
  marker::PhantomData,
  ptr::NonNull,
};
use std::{
  alloc::Global,
  boxed::Box,
  collections::BTreeMap,
  panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
  vec,
  vec::Vec,
};

thread_local! {
  /// The steps left until the action runs. 0: there is none.
  static STEPS: Cell<usize> = const { Cell::new(0) };
  static ACTION: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
  /// The allocations left until one finds no room, and no later one either. 0: there is
  /// room. [`FULL`]: one has found none.
  static ROOM: Cell<usize> = const { Cell::new(0) };
  /// The deallocations left until one unwinds, when it has freed its memory. 0: none does.
  static FREES: Cell<usize> = const { Cell::new(0) };
  static LIVE_BLOCKS: Cell<usize> = const { Cell::new(0) };
  /// The values, and the components with a destructor.
  static LIVE_ITEMS: Cell<usize> = const { Cell::new(0) };
}

const FULL: usize = usize::MAX;

/// Runs `action` at the `at`-th step from here.
fn arm(at: usize, action: impl FnOnce() + 'static) {
  STEPS.set(at);
  ACTION.set(Some(Box::new(action)));
}

/// Says whether the action has run, and forgets it.
fn disarm() -> bool {
  STEPS.set(0);
  ACTION.take().is_none()
}

/// A call into user code, or a look at the count of a node.
fn step() {
  let left = STEPS.get();
  STEPS.set(left.saturating_sub(1));
  if left == 1
    && let Some(action) = ACTION.take()
  {
    action();
  }
}

/// Unwinds without a word: the hook would print thousands of messages.
fn unwind() {
  resume_unwind(Box::new(()));
}

/// A component. There are three kinds of nodes: for bytes, for other components without
/// a destructor, and for those with one.
trait Letter: Component + 'static {
  fn of(letter: u8) -> Self;
  fn letter(&self) -> u8;
}

impl Letter for u8 {
  fn of(letter: u8) -> Self {
    letter
  }

  fn letter(&self) -> u8 {
    *self
  }
}

/// A letter whose clones and comparisons are steps, and can lie. `E` is what it has
/// beside that: nothing, or a destructor.
// Under Miri it is not as large as a byte, so that the question whether it is one has a
// quick answer. That question is asked at every look at an edge.
#[cfg_attr(miri, repr(align(2)))]
struct Comp<E>(u8, E);

/// Is counted while it lives.
struct Item(());

impl Default for Item {
  fn default() -> Self {
    LIVE_ITEMS.set(LIVE_ITEMS.get() + 1);
    Self(())
  }
}

impl Drop for Item {
  fn drop(&mut self) {
    LIVE_ITEMS.set(LIVE_ITEMS.get() - 1);
  }
}

impl<E: Default + 'static> Letter for Comp<E> {
  fn of(letter: u8) -> Self {
    Self(letter, E::default())
  }

  fn letter(&self) -> u8 {
    self.0
  }
}

impl<E: Default + 'static> Clone for Comp<E> {
  fn clone(&self) -> Self {
    step();
    Self::of(if lies(1) { any_letter() } else { self.0 })
  }
}

impl<E> PartialEq for Comp<E> {
  fn eq(&self, other: &Self) -> bool {
    self.0 == other.0
  }
}

impl<E> Eq for Comp<E> {}

impl<E> PartialOrd for Comp<E> {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl<E> Ord for Comp<E> {
  fn cmp(&self, other: &Self) -> Ordering {
    step();
    if lies(2) {
      any_order()
    } else {
      self.0.cmp(&other.0)
    }
  }
}

struct Val(u32, #[allow(dead_code, reason = "it counts")] Item);

impl Stored for Val {
  fn new(value: u32) -> Self {
    Self(value, Item::default())
  }

  fn get(&self) -> u32 {
    self.0
  }
}

impl Clone for Val {
  fn clone(&self) -> Self {
    step();
    Self::new(self.0)
  }
}

/// A value. A plain one lies in the edge that leads to it.
trait Stored: Clone + 'static {
  fn new(value: u32) -> Self;
  fn get(&self) -> u32;
}

impl Stored for u32 {
  fn new(value: u32) -> Self {
    value
  }

  fn get(&self) -> u32 {
    *self
  }
}

/// Runs a check for all kinds of nodes and values.
macro_rules! for_all_kinds {
  ($check:ident) => {
    $check::<u8, u32>();
    $check::<u8, Val>();
    $check::<Comp<()>, u32>();
    $check::<Comp<()>, Val>();
    $check::<Comp<Item>, u32>();
    $check::<Comp<Item>, Val>();
  };
}

struct Alloc;

impl Clone for Alloc {
  fn clone(&self) -> Self {
    step();
    Self
  }
}

// SAFETY: All requests go to Global with the original pointer and layout.
unsafe impl Allocator for Alloc {
  fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
    step();
    match ROOM.get() {
      0 => {}
      1 | FULL => {
        ROOM.set(FULL);
        return Err(AllocError);
      }
      left => ROOM.set(left - 1),
    }
    let block = Global.allocate(layout)?;
    LIVE_BLOCKS.set(LIVE_BLOCKS.get() + 1);
    Ok(block)
  }

  unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
    // SAFETY: This is a live allocation returned by Global above.
    unsafe { Global.deallocate(ptr, layout) };
    LIVE_BLOCKS.set(LIVE_BLOCKS.get() - 1);
    let left = FREES.get();
    FREES.set(left.saturating_sub(1));
    if left == 1 {
      unwind();
    }
  }
}

// SAFETY: All clones go to Global. A clone and a deallocation can unwind, which the traits
// forbid: an edit has to leave the trie right even then.
unsafe impl SharedAllocator for Alloc {}

fn assert_nothing_lives() {
  assert_eq!((LIVE_BLOCKS.get(), LIVE_ITEMS.get()), (0, 0));
}

/// Links whose count is a step: somebody else can let go of a node whenever this
/// trie looks at it.
struct StepKind;

impl Counter for StepKind {
  type Count = Cell<usize>;

  fn one() -> Cell<usize> {
    RcKind::one()
  }

  fn get(count: &Cell<usize>) -> usize {
    step();
    RcKind::get(count)
  }

  fn raise(count: &Cell<usize>) {
    RcKind::raise(count);
  }

  fn lower(count: &Cell<usize>) -> bool {
    RcKind::lower(count)
  }

  #[cfg(loom)]
  fn assert_alone(_: &mut Cell<usize>) {}
}

type Trie<P, C, V> = Root<P, C, V, Alloc>;
type Model = BTreeMap<Vec<u8>, u32>;

fn comps<C: Letter>(key: &[u8]) -> Vec<C> {
  key.iter().copied().map(C::of).collect()
}

/// Checks what holds for every trie, and gives back the entries.
fn entries<P: Counter, C: Letter, V: Stored>(trie: &Trie<P, C, V>) -> Model {
  let mut found = Model::new();
  let mut cursor = Cursor::<_, _, _, _, _, true>::new_in(Global);
  cursor.start(trie);
  while let Some(value) = cursor.next().unwrap() {
    let key = cursor.front_key().iter().map(C::letter).collect();
    found.insert(key, value.get());
  }
  assert_eq!(trie.len(), found.len());
  assert_eq!(trie.count_values(), found.len());
  assert_eq!(trie.link().is_none(), found.is_empty());
  assert!(trie.is_canonical());
  found
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
  Insert,
  Remove,
  DeleteExact,
  /// An upsert that gives another value back.
  Replace,
  /// An upsert that gives nothing back.
  TakeOut,
  /// The same two with `try_upsert_with`.
  TryReplace,
  TryTakeOut,
  RemoveDescendants,
  DeletePrefix,
  DrainDescendants,
  DrainPrefix,
}

const OPS: [Op; 11] = [
  Op::Insert,
  Op::Remove,
  Op::DeleteExact,
  Op::Replace,
  Op::TakeOut,
  Op::TryReplace,
  Op::TryTakeOut,
  Op::RemoveDescendants,
  Op::DeletePrefix,
  Op::DrainDescendants,
  Op::DrainPrefix,
];

const NEW: u32 = 1000;

/// How many entries an edit says that it met, and the values that it gave back.
type Outcome = (usize, Vec<u32>);

fn edit<P: Counter, C: Letter, V: Stored>(
  op: Op,
  trie: &mut Trie<P, C, V>,
  key: &[C],
) -> Result<Outcome, NoRoom> {
  let key = walk(key);
  let one = |value: Option<V>| {
    (
      usize::from(value.is_some()),
      value.iter().map(V::get).collect(),
    )
  };
  let all = |values: Vec<V, Alloc>| {
    let outcome: Outcome = (values.len(), values.iter().map(V::get).collect());
    // Here and not at the end: what a block gives back leaks if a destructor unwinds there
    // (rust-lang/rust#47949).
    drop(values);
    outcome
  };
  let some = |count| (count, vec![]);
  Ok(match op {
    Op::Insert => one(trie.insert(key, V::new(NEW))?),
    Op::Remove => one(trie.remove(key)?),
    Op::DeleteExact => some(usize::from(trie.delete_exact(key)?)),
    Op::Replace | Op::TakeOut | Op::TryReplace | Op::TryTakeOut => {
      let keeps = matches!(op, Op::Replace | Op::TryReplace);
      let tries = matches!(op, Op::TryReplace | Op::TryTakeOut);
      let mut seen = None;
      let f = |old: Option<V>| {
        step();
        seen = old.as_ref().map(V::get);
        drop(old);
        step();
        if !tries {
          // A removal that fails from here on can end the process.
          STEPS.set(0);
        }
        keeps.then(|| V::new(NEW))
      };
      if tries {
        trie.try_upsert_with(key, f)?;
      } else {
        trie.upsert_with(key, f)?;
      }
      (usize::from(seen.is_some()), seen.into_iter().collect())
    }
    Op::RemoveDescendants => some(trie.remove_descendants(key)?),
    Op::DeletePrefix => some(trie.delete_prefix(key)?),
    Op::DrainDescendants => all(trie.drain_descendants(key)?),
    Op::DrainPrefix => all(trie.drain_prefix(key)?),
  })
}

fn expected(op: Op, model: &mut Model, key: &[u8]) -> Outcome {
  let one = |value: Option<u32>| (usize::from(value.is_some()), value.into_iter().collect());
  match op {
    Op::Insert | Op::Replace | Op::TryReplace => one(model.insert(key.to_vec(), NEW)),
    Op::Remove | Op::TakeOut | Op::TryTakeOut => one(model.remove(key)),
    Op::DeleteExact => (usize::from(model.remove(key).is_some()), vec![]),
    _ => {
      let with_key = matches!(op, Op::DeletePrefix | Op::DrainPrefix);
      let goes = |other: &[u8]| other.starts_with(key) && (with_key || other.len() > key.len());
      let values: Vec<u32> = model
        .iter()
        .filter(|(other, _)| goes(other))
        .map(|(_, value)| *value)
        .collect();
      model.retain(|other, _| !goes(other));
      let is_drain = matches!(op, Op::DrainDescendants | Op::DrainPrefix);
      (values.len(), if is_drain { values } else { vec![] })
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sharing {
  /// There is no snapshot.
  Own,
  /// A snapshot shares all nodes.
  All,
  /// A snapshot shares all nodes but those on the way to this entry.
  AllBut(usize),
}

/// Whether the closure of this edit can get the value itself, and not a copy.
fn can_lend<V>(op: Op, sharing: Sharing) -> bool {
  let has_closure = matches!(
    op,
    Op::Replace | Op::TakeOut | Op::TryReplace | Op::TryTakeOut
  );
  has_closure && sharing != Sharing::All && !is_plain::<V>()
}

/// A trie, a snapshot of it, and its entries.
type World<P, C, V> = (Trie<P, C, V>, Option<Trie<P, C, V>>, Model);

/// A trie with these keys, and a snapshot of it.
fn world<P: Counter, C: Letter, V: Stored>(keys: &[&[u8]], sharing: Sharing) -> World<P, C, V> {
  let mut trie = Trie::<P, C, V>::new_in(Alloc);
  let mut model = Model::new();
  let mut insert = |trie: &mut Trie<P, C, V>, i: usize| {
    let value = i as u32;
    model.insert(keys[i].to_vec(), value);
    trie
      .insert(walk(&comps::<C>(keys[i])), V::new(value))
      .unwrap();
  };
  for i in 0..keys.len() {
    insert(&mut trie, i);
  }
  let snapshot = match sharing {
    Sharing::Own => None,
    Sharing::All => Some(trie.clone()),
    Sharing::AllBut(i) => {
      let snapshot = trie.clone();
      insert(&mut trie, i);
      Some(snapshot)
    }
  };
  (trie, snapshot, model)
}

const LONG: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// More than a node of bytes keeps in a list.
static WIDE: [&[u8]; 17] = [
  b"0", b"1", b"2", b"3", b"4", b"5", b"6", b"7", b"8", b"C", b"D", b"E", b"F", b"G", b"H", b"I",
  b"J",
];

/// The steps at which something fails, one after the other. A loop over them ends when an
/// edit has no more. Miri is slow, so there each of the seven targets of the CI takes every
/// seventh step, and between them they take all.
fn steps() -> impl Iterator<Item = usize> {
  const TARGET: usize = if cfg!(target_vendor = "apple") {
    0
  } else if cfg!(target_arch = "aarch64") {
    1
  } else if cfg!(target_arch = "x86_64") {
    2
  } else if cfg!(target_arch = "x86") {
    3
  } else if cfg!(target_arch = "powerpc64") {
    4
  } else if cfg!(target_arch = "s390x") {
    5
  } else {
    6
  };
  let (first, stride) = if cfg!(miri) { (1 + TARGET, 7) } else { (1, 1) };
  (first..).step_by(stride)
}

/// Runs `check` for every edit at every interesting place of these tries.
fn for_each_case(mut check: impl FnMut(&[&[u8]], Op, &[u8], Sharing)) {
  let tries: &[&[&[u8]]] = &[
    &[b"a", b"abc", b"abd", b"ax", b"b"],
    // Labels that join to one with a buffer, and one that has a buffer already.
    &[&LONG[..9], &LONG[..18], b"abcdefghiX", b"b"],
    &[&LONG[..18], &LONG[..25], b"abcdefghijklmnopqrX"],
    // A label with as much room to spare as it needs. No part of it keeps the buffer.
    &[LONG, &LONG[..18]],
    // Room for one edge more, none, and none in the list of bytes.
    &WIDE[..15],
    &WIDE[..16],
    &WIDE,
    &[b"", b"a"],
    &[b"ab"],
    &[],
  ];
  let places: &[&[u8]] = &[
    b"",
    b"a",
    b"ab",
    b"abc",
    b"abce",
    b"ac",
    b"b",
    b"3",
    b"9",
    &LONG[..9],
    &LONG[..12],
    &LONG[..17],
    &LONG[..18],
    &LONG[..25],
  ];
  let (tries, places) = if cfg!(miri) {
    (&tries[..1], &places[1..4])
  } else {
    (tries, places)
  };
  for keys in tries {
    for op in OPS {
      for place in places {
        check(keys, op, place, Sharing::Own);
        check(keys, op, place, Sharing::All);
        for i in 0..keys.len().min(2) {
          check(keys, op, place, Sharing::AllBut(i));
        }
      }
    }
  }
}

fn check_unwinding<C: Letter, V: Stored>() {
  for_each_case(|keys, op, place, sharing| {
    let key = comps::<C>(place);
    for at in steps() {
      let (mut trie, snapshot, mut model) = world::<RcKind, C, V>(keys, sharing);
      let before = entries(&trie);
      let kept = snapshot.as_ref().map(entries);

      arm(at, unwind);
      let result = catch_unwind(AssertUnwindSafe(|| edit(op, &mut trie, &key)));
      let unwound = disarm();

      let now = entries(&trie);
      match result {
        Ok(outcome) => {
          assert_eq!(outcome.unwrap(), expected(op, &mut model, place));
          assert_eq!(now, model);
        }
        Err(_) => {
          // A value of the trie's own that the closure has had is gone.
          let mut without = before.clone();
          without.remove(place);
          assert!(
            now == before || (can_lend::<V>(op, sharing) && now == without),
            "{op:?} at {place:?} in {keys:?}, {sharing:?}, step {at}: {now:?}"
          );
        }
      }
      assert_eq!(snapshot.as_ref().map(entries), kept);
      drop((trie, snapshot));
      if !unwound {
        break;
      }
    }
    drop(key);
    assert_nothing_lives();
  });
}

#[test]
fn an_edit_that_unwinds_changes_nothing() {
  for_all_kinds!(check_unwinding);
}

fn check_a_full_allocator<C: Letter, V: Stored>() {
  for_each_case(|keys, op, place, sharing| {
    if op == Op::TakeOut {
      // This can end the process. `TryTakeOut` is the same edit and does not.
      return;
    }
    let key = comps::<C>(place);
    for at in steps() {
      let (mut trie, snapshot, mut model) = world::<RcKind, C, V>(keys, sharing);
      let before = entries(&trie);
      ROOM.set(at);
      let result = edit(op, &mut trie, &key);
      let was_full = ROOM.replace(0) == FULL;
      match result {
        Ok(outcome) => {
          // A value that comes back needs no room, although that for a removal was asked for.
          assert!(!was_full || (op == Op::TryReplace && can_lend::<V>(op, sharing)));
          assert_eq!(outcome, expected(op, &mut model, place));
          assert_eq!(entries(&trie), model);
        }
        Err(_) => assert_eq!(entries(&trie), before),
      }
      assert_eq!(
        snapshot
          .as_ref()
          .map_or(0, |snapshot| entries(snapshot).len()),
        if snapshot.is_some() { keys.len() } else { 0 }
      );
      drop((trie, snapshot));
      if !was_full {
        break;
      }
    }
    drop(key);
    assert_nothing_lives();
  });
}

#[test]
fn an_edit_without_room_changes_nothing() {
  for_all_kinds!(check_a_full_allocator);
}

/// Every deallocation of an edit unwinds once.
fn check_deallocations<C: Letter, V: Stored>(
  keys: &[&[u8]],
  op: Op,
  place: &[u8],
  sharing: Sharing,
) {
  let key = comps::<C>(place);
  for at in steps() {
    let (mut trie, snapshot, before) = world::<RcKind, C, V>(keys, sharing);
    let mut after = before.clone();
    let outcome = expected(op, &mut after, place);
    let kept = snapshot.as_ref().map(entries);

    FREES.set(at);
    let result = catch_unwind(AssertUnwindSafe(|| edit(op, &mut trie, &key)));
    let unwound = FREES.replace(0) == 0;

    let now = entries(&trie);
    assert_eq!(result.is_err(), unwound);
    match result {
      Ok(result) => assert_eq!((result.unwrap(), now), (outcome, after)),
      Err(_) => assert!(
        now == before || now == after,
        "{op:?} at {place:?} in {keys:?}, {sharing:?}, deallocation {at}: {now:?}"
      ),
    }
    assert_eq!(snapshot.as_ref().map(entries), kept);
    drop((trie, snapshot));
    if !unwound {
      break;
    }
  }
  drop(key);
  assert_nothing_lives();
}

fn check_all_deallocations<C: Letter, V: Stored>() {
  for_each_case(check_deallocations::<C, V>);
}

/// The allocator frees what is left over when the entries and the length are right.
#[test]
fn an_edit_is_whole_when_a_deallocation_unwinds() {
  for_all_kinds!(check_all_deallocations);
}

/// The way to these places has more levels below the snapshot than are kept without memory.
#[test]
fn an_edit_far_below_a_snapshot_is_whole_when_a_deallocation_unwinds() {
  let mut keys: Vec<_> = (1..=18).map(|len| &LONG[..len]).collect();
  keys.push(LONG);
  for op in OPS {
    for place in [&LONG[..18], &LONG[..20], LONG] {
      check_deallocations::<u8, u32>(&keys, op, place, Sharing::All);
    }
  }
}

/// A node can turn from shared to ours at every step of an edit.
fn check_a_snapshot_that_goes<C: Letter, V: Stored>() {
  for_each_case(|keys, op, place, sharing| {
    let key = comps::<C>(place);
    for at in steps() {
      let (mut trie, snapshot, mut model) = world::<StepKind, C, V>(keys, sharing);
      let Some(snapshot) = snapshot else {
        return;
      };
      arm(at, move || drop(snapshot));
      let outcome = edit(op, &mut trie, &key).unwrap();
      let has_gone = disarm();
      assert_eq!(
        outcome,
        expected(op, &mut model, place),
        "{op:?} at {place:?} in {keys:?}, {sharing:?}, step {at}"
      );
      assert_eq!(entries(&trie), model);
      if !has_gone {
        break;
      }
    }
    drop(key);
    assert_nothing_lives();
  });
}

#[test]
fn an_edit_is_right_when_the_last_snapshot_goes_on_the_way() {
  for_all_kinds!(check_a_snapshot_that_goes);
}

thread_local! {
  static RANDOM: Cell<u64> = const { Cell::new(0) };
  /// Which functions of [`Comp`] and [`Shifty`] lie, as bits.
  static LIES: Cell<u8> = const { Cell::new(0) };
}

fn random(below: usize) -> usize {
  let mut x = RANDOM.get();
  x ^= x << 13;
  x ^= x >> 7;
  x ^= x << 17;
  RANDOM.set(x);
  (x >> 32) as usize % below
}

fn lies(function: u8) -> bool {
  LIES.get() & function != 0 && random(3) == 0
}

fn any_letter() -> u8 {
  b"abcd"[random(4)]
}

fn any_order() -> Ordering {
  [Ordering::Less, Ordering::Equal, Ordering::Greater][random(3)]
}

/// A key whose functions can lie.
struct Shifty<C>(Vec<u8>, PhantomData<C>);

impl<C: Letter> RadixKey for Shifty<C> {
  type Component<'a> = &'a u8;
  type Stored = C;
  type Iter<'a> = core::slice::Iter<'a, u8>;

  fn components(&self) -> Self::Iter<'_> {
    self.0.iter()
  }

  fn to_stored(c: &u8) -> C {
    C::of(if lies(4) { any_letter() } else { *c })
  }

  fn compare(owned: &C, walked: &u8) -> Ordering {
    if lies(8) {
      any_order()
    } else {
      owned.letter().cmp(walked)
    }
  }
}

fn check_a_key_type_that_lies<C: Letter, V: Stored>() {
  let check = |trie: &Trie<RcKind, C, V>| {
    assert_eq!(trie.count_values(), trie.len());
    let mut nodes: Vec<_> = trie.link().map(Link::node).into_iter().collect();
    while let Some(node) = nodes.pop() {
      assert!(node.edges().iter().all(|edge| !edge.label().is_empty()));
      assert!(node.edges().iter().all(Edge::label_is_in_place));
      let children = node.edges().iter().filter_map(Edge::child);
      nodes.extend(children.map(Link::node));
    }
  };

  RANDOM.set(0x2545_f491_4f6c_dd1d);
  let worlds = if cfg!(miri) { 4 } else { 600 };
  for world in 0..worlds {
    let mut trie = Trie::<RcKind, C, V>::new_in(Alloc);
    let mut snapshots = Vec::new();
    let liars = [1, 2, 4, 8, 15][world % 5];
    for _ in 0..60 {
      match random(20) {
        0 => snapshots.push(trie.clone()),
        1 => drop(snapshots.pop()),
        _ => {}
      }
      let letters = (0..random(4)).map(|_| any_letter()).collect();
      let key = Shifty::<C>(letters, PhantomData);
      let walk = IterWalk::new(&key);
      LIES.set(if random(4) == 0 { 0 } else { liars });
      // An assertion may refuse the edit, before anything has changed.
      let _ = catch_unwind(AssertUnwindSafe(|| match random(10) {
        0..5 => trie.insert(walk, V::new(1)).map(|_| ()),
        5 => trie.remove(walk).map(|_| ()),
        6 => trie.delete_exact(walk).map(|_| ()),
        7 => {
          let keeps = random(2) == 0;
          let f = |_: Option<V>| keeps.then(|| V::new(2));
          if random(2) == 0 {
            trie.upsert_with(walk, f)
          } else {
            trie.try_upsert_with(walk, f)
          }
        }
        8 => trie.remove_descendants(walk).map(|_| ()),
        _ => trie.drain_prefix(walk).map(|_| ()),
      }));
      LIES.set(0);
      check(&trie);
      snapshots.iter().for_each(check);
    }
    drop((trie, snapshots));
    assert_nothing_lives();
  }
}

/// A key type that lies can lose entries. It cannot break the trie: the length is the
/// number of values, no label is empty, each lies where it should, and everything is freed
/// once.
#[test]
fn a_key_type_that_lies_breaks_nothing() {
  for_all_kinds!(check_a_key_type_that_lies);
}

/// A key type that lies can fill a node of bytes with edges for one byte. The node
/// never gets more of them than there are bytes.
#[test]
fn a_node_has_no_more_edges_than_there_are_bytes() {
  thread_local! {
    static IS_SEARCH: Cell<bool> = const { Cell::new(false) };
  }
  /// It says 255 to a search, which never finds that, and 0 to the label.
  struct TwoFaced;
  impl RadixKey for TwoFaced {
    type Component<'a> = u8;
    type Stored = u8;
    type Iter<'a> = core::iter::Once<u8>;

    fn components(&self) -> Self::Iter<'_> {
      core::iter::once(0)
    }

    fn to_stored(_: u8) -> u8 {
      if IS_SEARCH.replace(false) { 255 } else { 0 }
    }

    fn compare(_: &u8, _: u8) -> Ordering {
      Ordering::Less
    }
  }

  let mut trie = Trie::<RcKind, u8, Val>::new_in(Alloc);
  let mut insert = |is_search| {
    IS_SEARCH.set(is_search);
    trie.insert(IterWalk::new(&TwoFaced), Val::new(1))
  };
  // There is no search in an empty trie.
  insert(false).unwrap();
  for _ in 1..256 {
    assert!(insert(true).unwrap().is_none());
  }
  assert!(catch_unwind(AssertUnwindSafe(|| insert(true))).is_err());
  assert_eq!((trie.len(), trie.count_values()), (256, 256));
  assert_eq!(trie.root_child_count(), 256);
  drop(trie);
  assert_nothing_lives();
}

/// Targeted OOM and unwind sweep that runs even under Miri for shapes that `for_each_case`
/// trims under `cfg!(miri)`: long heap labels (> 16), wide byte tables (> 16 edges),
/// empty key / empty trie, and `ArcKind`.
fn check_targeted_oom_and_unwind<P: Counter, C: Letter, V: Stored>() {
  let cases: &[(&[&[u8]], Op, &[u8], Sharing)] = &[
    (
      &[&LONG[..9], &LONG[..18], b"abcdefghiX", b"b"],
      Op::Insert,
      &LONG[..12],
      Sharing::All,
    ),
    (
      &[&LONG[..9], &LONG[..18], b"abcdefghiX", b"b"],
      Op::Remove,
      &LONG[..9],
      Sharing::AllBut(0),
    ),
    (
      &[&LONG[..9], &LONG[..18], b"abcdefghiX", b"b"],
      Op::DrainPrefix,
      &LONG[..9],
      Sharing::All,
    ),
    (&WIDE, Op::Insert, b"9", Sharing::All),
    (&WIDE, Op::Remove, b"3", Sharing::All),
    (&WIDE, Op::DeletePrefix, b"3", Sharing::Own),
    (&[b"", b"a"], Op::Remove, b"", Sharing::All),
    (&[], Op::Insert, b"", Sharing::Own),
  ];

  for &(keys, op, place, sharing) in cases {
    let key = comps::<C>(place);
    // OOM sweep.
    for at in steps() {
      let (mut trie, snapshot, mut model) = world::<P, C, V>(keys, sharing);
      let before = entries(&trie);
      let kept = snapshot.as_ref().map(entries);
      ROOM.set(at);
      let result = edit(op, &mut trie, &key);
      let was_full = ROOM.replace(0) == 0;
      match result {
        Ok(outcome) => {
          assert!(!was_full);
          assert_eq!(outcome, expected(op, &mut model, place));
          assert_eq!(entries(&trie), model);
        }
        Err(_) => assert_eq!(entries(&trie), before),
      }
      assert_eq!(snapshot.as_ref().map(entries), kept);
      drop((trie, snapshot));
      if !was_full {
        break;
      }
    }
    // Unwind sweep.
    for at in steps() {
      let (mut trie, snapshot, mut model) = world::<P, C, V>(keys, sharing);
      let before = entries(&trie);
      let kept = snapshot.as_ref().map(entries);
      arm(at, unwind);
      let result = catch_unwind(AssertUnwindSafe(|| edit(op, &mut trie, &key)));
      let unwound = disarm();
      match result {
        Ok(outcome) => {
          assert_eq!(outcome.unwrap(), expected(op, &mut model, place));
          assert_eq!(entries(&trie), model);
        }
        Err(_) => {
          assert_eq!(entries(&trie), before);
        }
      }
      assert_eq!(snapshot.as_ref().map(entries), kept);
      drop((trie, snapshot));
      if !unwound {
        break;
      }
    }
    drop(key);
    assert_nothing_lives();
  }
}

#[test]
fn miri_long_labels_wide_table_and_arc_kind_oom_and_unwind() {
  check_targeted_oom_and_unwind::<ArcKind, u8, Val>();
  check_targeted_oom_and_unwind::<ArcKind, Comp<Item>, Val>();
  check_targeted_oom_and_unwind::<RcKind, u8, u32>();
}
