use super::*;
use crate::node::tests::{BigAlloc, Tracked};
use core::{cell::Cell, fmt::Debug, ops::Range};
use std::{
  format,
  panic::{AssertUnwindSafe, catch_unwind},
  string::String,
  vec::Vec,
};

type Build<'b, C> = &'b dyn Fn(&BigAlloc) -> Label<C, BigAlloc>;

/// Labels of all lengths around the border between edge and buffer.
fn check_lengths<C: Clone + PartialEq + Debug>(make: impl Fn(usize) -> C) {
  let inline = Parts::<C>::INLINE;
  assert!((1..=16).contains(&inline));
  for n in 0..2 * inline + 3 {
    let expected: Vec<C> = (0..n).map(&make).collect();
    let build: [Build<'_, C>; 4] = [
      &|alloc| Label::collect((0..n).map(&make), alloc.clone()).unwrap(),
      // An iterator that does not know its length.
      &|alloc| Label::collect((0..n).map(&make).filter(|_| true), alloc.clone()).unwrap(),
      &|alloc| Label::copy_of(&expected, alloc.clone()).unwrap(),
      &|alloc| {
        let label = Label::copy_of(&expected, alloc.clone()).unwrap();
        Label::copy_of_parts(&label.parts, alloc.clone()).unwrap()
      },
    ];
    for build in build {
      let alloc = BigAlloc::default();
      let label = build(&alloc);
      assert_eq!(&*label, expected.as_slice());
      assert_eq!(alloc.live(), usize::from(n > inline));
      drop(label);
      alloc.assert_empty();
    }
  }
}

#[test]
fn components_are_in_the_edge_or_in_a_buffer() {
  check_lengths(|i| i as u8);
  check_lengths(|i| i as u32);
  check_lengths(|i| i as u64);
  check_lengths(|i| [i as u64; 2]);
  check_lengths(|i| [i as u64; 5]);
  check_lengths(|i| format!("component {i}"));
  assert_eq!(Parts::<u8>::INLINE, 16);
  assert_eq!(Parts::<u32>::INLINE, 4);
  assert_eq!(Parts::<[u64; 5]>::INLINE, 1);
}

/// Joins a label of `len` components, which has room for `room` of them, and one of `more`.
/// If this needs an allocation, that fails once, and nothing has changed then.
fn check_join<C>(
  (len, room, more): (usize, usize, usize),
  make: &impl Fn(usize) -> C,
  id: &impl Fn(&C) -> usize,
) {
  let alloc = BigAlloc::default();
  let parts = |range: Range<usize>, room| {
    let mut label = Label::with_room(room, &alloc).unwrap();
    label.fill(&mut range.map(make));
    label.into_parts().0
  };
  let (mut up, mut low) = (parts(0..len, room), parts(len..len + more, more));
  up.set_mark(true);
  let (start, live) = (up.start(), alloc.live());

  let grows = len + more > room;
  alloc.set_room(Some(0));
  assert_eq!(Label::room_for(&up, &low, &alloc).is_err(), grows);
  alloc.set_room(None);
  let mut new = Label::room_for(&up, &low, &alloc).unwrap();
  assert_eq!(new.is_some(), grows);
  assert_eq!((up.start(), up.len(), low.len()), (start, len, more));

  // SAFETY: All of them have come from this allocator.
  unsafe { Label::join(&mut up, &mut low, new.as_mut()) };
  assert!(up.as_slice().iter().map(id).eq(0..len + more));
  assert!(up.mark(), "it belongs to the edge");
  assert!(up.suits(len + more));
  assert_eq!(up.room(), if grows { len + more } else { room });
  // Nothing has been freed yet.
  assert_eq!(alloc.live(), live + usize::from(grows));
  assert!(low.as_slice().is_empty());
  assert!(new.as_ref().is_none_or(|old| old.is_empty()));
  // SAFETY: The labels have come from this allocator.
  let labels = unsafe { [up, low].map(|parts| Label::from_parts(parts, &alloc)) };
  drop((labels, new));
  alloc.assert_empty();
}

fn check_joins<C>(make: impl Fn(usize) -> C, id: impl Fn(&C) -> usize) {
  let inline = Parts::<C>::INLINE;
  let long = inline + 1;
  for (len, room) in [
    (0, inline),
    (1, inline),
    (inline, inline),
    (long, long),
    (long, 2 * long),
  ] {
    for more in [1, room - len, room - len + 1, 40] {
      check_join((len, room, more), &make, &id);
    }
  }
}

#[test]
fn only_a_label_that_grows_needs_a_buffer() {
  check_joins(|i| i as u8, |byte| usize::from(*byte));
  check_joins(|i| i as u32, |number| *number as usize);
  let (made, drops) = (Cell::new(0), Cell::new(0));
  let make = |id| {
    made.set(made.get() + 1);
    Tracked::new(id, &drops, None)
  };
  check_joins(make, |item| item.id);
  assert_eq!(drops.get(), made.get());
}

/// Cuts a label of `len` components at `at`, which has room for `room` of them. Every
/// allocation fails once, and nothing has changed then.
fn check_cut<C>(
  (len, room, at): (usize, usize, usize),
  make: &impl Fn(usize) -> C,
  id: &impl Fn(&C) -> usize,
) {
  let alloc = BigAlloc::default();
  let mut label = Label::with_room(room, &alloc).unwrap();
  label.fill(&mut (0..len).map(make));
  let (mut parts, _) = label.into_parts();
  parts.set_mark(true);
  let (start, live) = (parts.start(), alloc.live());
  let is = |parts: &Parts<C>, ids: Range<usize>| parts.as_slice().iter().map(id).eq(ids);

  let mut made = 0;
  let (tail, left_over) = loop {
    alloc.set_room(Some(made));
    // SAFETY: The label has come from this allocator.
    if let Ok(cut) = unsafe { Label::cut_off(&mut parts, at, &alloc) } {
      break cut;
    }
    assert!(is(&parts, 0..len) && parts.mark());
    assert_eq!((parts.start(), alloc.live()), (start, live));
    made += 1;
  };

  let behind = len - at;
  assert!(is(&parts, 0..at) && is(&tail.parts, at..len));
  assert!(parts.suits(at) && tail.parts.suits(behind));
  assert!(parts.mark(), "it belongs to the edge");

  // The longer half keeps a buffer that is not too large for it. Nothing is freed yet.
  let needs_buffer = |len: usize| len > Parts::<C>::INLINE;
  let longer = at.max(behind);
  let keeps = needs_buffer(room) && needs_buffer(longer) && room <= 2 * longer;
  let buffers = [at, behind].map(needs_buffer).map(usize::from);
  assert_eq!(made, buffers[0] + buffers[1] - usize::from(keeps));
  assert_eq!(alloc.live(), live + made);
  assert_eq!(left_over.is_some(), needs_buffer(room) && !keeps);
  if needs_buffer(room) {
    let keeper = match &left_over {
      Some(label) => &label.parts,
      None if at >= behind => &parts,
      None => &tail.parts,
    };
    assert_eq!(keeper.start(), start);
  }
  assert!(left_over.as_ref().is_none_or(|label| label.is_empty()));
  // SAFETY: The label has come from this allocator.
  drop((unsafe { Label::from_parts(parts, &alloc) }, tail, left_over));
  alloc.assert_empty();
}

fn check_cuts<C>(make: impl Fn(usize) -> C, id: impl Fn(&C) -> usize) {
  let lens: &[usize] = if cfg!(miri) {
    &[2, 9, 17, 33]
  } else {
    &[2, 9, 16, 17, 30, 32, 33, 40, 100]
  };
  for &len in lens {
    for at in 0..=len {
      check_cut((len, len, at), &make, &id);
      check_cut((len, 2 * len, at), &make, &id);
    }
  }
}

#[test]
fn both_halves_of_a_label_lie_where_they_should() {
  check_cuts(|i| i as u8, |byte| usize::from(*byte));
  check_cuts(|i| i as u32, |number| *number as usize);
  let (made, drops) = (Cell::new(0), Cell::new(0));
  let make = |id| {
    made.set(made.get() + 1);
    Tracked::new(id, &drops, None)
  };
  check_cuts(make, |item| item.id);
  assert_eq!(drops.get(), made.get());
}

/// Promises so many items more than it has.
struct Boaster<I>(I, usize);

impl<I: Iterator> Iterator for Boaster<I> {
  type Item = I::Item;

  fn next(&mut self) -> Option<I::Item> {
    self.0.next()
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    (self.0.size_hint().0 + self.1, None)
  }
}

#[test]
fn a_promise_that_is_not_kept_leaves_no_room_to_spare() {
  for (len, more) in [(0u8, 20), (5, 20), (16, 1), (17, 17), (17, 18), (40, 100)] {
    let alloc = BigAlloc::default();
    let label = Label::collect(Boaster(0..len, more), &alloc).unwrap();
    assert!(label.iter().copied().eq(0..len));
    assert!(label.parts.suits(label.len()));
    assert_eq!(alloc.live(), usize::from(len > 16));
    drop(label);
    alloc.assert_empty();
  }
}

#[test]
fn components_only_move_into_room_that_is_there() {
  let alloc = BigAlloc::default();
  let (mut more, _) = Label::collect(0..9u64, &alloc).unwrap().into_parts();
  let mut label = Label::copy_of(&[1u64], &alloc).unwrap();
  for at in [0, 10] {
    let append = AssertUnwindSafe(|| label.parts.append(&mut more, at));
    assert!(catch_unwind(append).is_err());
  }
  for at in [9, 10] {
    let append = AssertUnwindSafe(|| label.parts.append_first(&mut more, at));
    assert!(catch_unwind(append).is_err());
  }
  assert!(catch_unwind(AssertUnwindSafe(|| label.extend(&[2, 3]))).is_err());
  assert_eq!(&*label, [1]);
  assert!(more.as_slice().iter().copied().eq(0..9));
  // SAFETY: The parts have come from a label with this allocator.
  drop((label, unsafe { Label::from_parts(more, &alloc) }));
  alloc.assert_empty();
}

#[test]
fn a_label_that_is_too_long_changes_nothing() {
  for len in [2, 3] {
    let alloc = BigAlloc::default();
    let mut label = Label::collect(0..len as u64, &alloc).unwrap();
    let live = alloc.live();
    for room in [usize::MAX, isize::MAX as usize, MOST + 1] {
      assert!(catch_unwind(AssertUnwindSafe(|| label.resize(room))).is_err());
    }
    assert_eq!(alloc.live(), live);
    assert!(label.iter().copied().eq(0..len as u64));
    drop(label);
    alloc.assert_empty();
  }
}

#[test]
fn zero_sized_components_never_allocate() {
  thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
  }
  #[repr(align(128))]
  struct Zst;
  impl Drop for Zst {
    fn drop(&mut self) {
      DROPS.set(DROPS.get() + 1);
    }
  }

  let alloc = BigAlloc::default();
  let mut label = Label::collect((0..40).map(|_| Zst), &alloc).unwrap();
  label.resize(MOST).unwrap();
  assert_eq!(label.len(), 40);
  assert_eq!(label.as_ptr().align_offset(128), 0);
  let (mut head, _) = label.into_parts();
  // SAFETY: The parts have come from a label with this allocator.
  let (tail, left_over) = unsafe { Label::cut_off(&mut head, 10, &alloc) }.unwrap();
  assert!(left_over.is_none());
  assert_eq!((head.as_slice().len(), tail.len()), (10, 30));
  drop(tail);
  assert_eq!(DROPS.get(), 30);
  // SAFETY: The parts have come from a label with this allocator.
  drop(unsafe { Label::from_parts(head, &alloc) });
  assert_eq!(DROPS.get(), 40);
  assert_eq!(alloc.allocations(), 0);
}

#[test]
fn a_buffer_is_aligned_like_an_edge() {
  #[repr(align(128))]
  struct Aligned<'a>(&'a Cell<usize>);
  impl Drop for Aligned<'_> {
    fn drop(&mut self) {
      self.0.set(self.0.get() + 1);
    }
  }

  let alloc = BigAlloc::default();
  for n in [1, 2, 5] {
    let drops = Cell::new(0);
    let label = Label::collect((0..n).map(|_| Aligned(&drops)), &alloc).unwrap();
    assert_eq!(label.as_ptr().align_offset(128), 0);
    drop(label);
    assert_eq!(drops.get(), n);
    alloc.assert_empty();
  }
}

#[test]
fn an_iterator_that_unwinds_leaks_nothing() {
  let alloc = BigAlloc::default();
  for (at, knows_its_length) in [(0, false), (1, false), (2, false), (20, false), (20, true)] {
    let drops = Cell::new(0);
    let items = (0..32).map(|i| {
      assert_ne!(i, at, "next");
      Tracked::new(i, &drops, None)
    });
    let unwound = catch_unwind(AssertUnwindSafe(|| {
      if knows_its_length {
        Label::collect(items, alloc.clone())
      } else {
        Label::collect(items.filter(|_| true), alloc.clone())
      }
    }));
    assert!(unwound.is_err());
    assert_eq!(drops.get(), at);
    alloc.assert_empty();
  }
}

#[test]
fn a_clone_or_a_destructor_that_unwinds_leaks_nothing() {
  let alloc = BigAlloc::default();
  for len in [1, 8, 32] {
    let drops = Cell::new(0);
    // The clone of number 3 unwinds, which comes last here.
    let ids = (3..3 + len).rev();
    let source: Vec<_> = ids.map(|i| Tracked::new(i, &drops, None)).collect();
    let copy = catch_unwind(AssertUnwindSafe(|| Label::copy_of(&source, alloc.clone())));
    assert!(copy.is_err());
    assert_eq!(drops.get(), len - 1);
    alloc.assert_empty();

    let drops = Cell::new(0);
    let components = (0..len).map(|i| Tracked::new(i, &drops, Some(len / 2)));
    let label = Label::collect(components, alloc.clone()).unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| drop(label))).is_err());
    assert_eq!(drops.get(), len);
    alloc.assert_empty();
  }
}

#[test]
fn a_label_can_borrow_the_allocator_of_the_trie() {
  let alloc = BigAlloc::default();
  for n in [3, 30] {
    let label = Label::collect((0..n).map(|i| format!("{i}")), alloc.clone()).unwrap();
    let lent = label.lend(&alloc);
    assert_eq!(alloc.owners(), 1);
    assert!(
      lent
        .iter()
        .map(String::as_str)
        .eq((0..n).map(|i| format!("{i}")))
    );
    drop(lent);
    alloc.assert_empty();
  }
}
