use super::*;
use crate::node::tests::{BigAlloc, Tracked};
use core::{cell::Cell, fmt::Debug};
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

#[test]
fn only_a_label_that_grows_needs_a_buffer() {
  for (len, more) in [(0, 1), (0, 2), (1, 1), (4, 3)] {
    let alloc = BigAlloc::default();
    let drops = Cell::new(0);
    let parts = |range: core::ops::Range<usize>| {
      let components = range.map(|i| Tracked::new(i, &drops, None));
      Label::collect(components, &alloc).unwrap()
    };
    let mut label = parts(0..len);
    let (mut tail, _) = parts(len..len + more).into_parts();
    let blocks = alloc.live();
    label.reserve(more).unwrap();
    label.reserve(more).unwrap();
    let grew = len + more > Parts::<Tracked<'_>>::INLINE;
    assert_eq!(alloc.live(), blocks + usize::from(grew && len <= 1));
    label.append(&mut tail, 0);
    assert!(label.iter().map(|item| item.id).eq(0..len + more));
    assert!(tail.as_slice().is_empty());
    assert_eq!(drops.get(), 0);
    // SAFETY: The parts have come from a label with this allocator.
    drop((label, unsafe { Label::from_parts(tail, &alloc) }));
    assert_eq!(drops.get(), len + more);
    alloc.assert_empty();
  }
}

#[test]
fn a_label_is_cut_and_joined_without_a_copy() {
  let alloc = BigAlloc::default();
  for len in [2, 9, 16, 17, 40] {
    for at in 0..=len {
      let drops = Cell::new(0);
      let components = (0..len).map(|i| Tracked::new(i, &drops, None));
      let (mut head, _) = Label::collect(components, &alloc).unwrap().into_parts();
      let mut tail = Label::with_room(len - at, &alloc).unwrap();
      tail.append(&mut head, at);
      assert!(head.as_slice().iter().map(|item| item.id).eq(0..at));
      assert!(tail.iter().map(|item| item.id).eq(at..len));

      // The head has the room still.
      let (mut tail, _) = tail.into_parts();
      head.append(&mut tail, 0);
      assert!(head.as_slice().iter().map(|item| item.id).eq(0..len));
      assert_eq!(drops.get(), 0);
      // SAFETY: Both have come from labels with this allocator.
      drop(unsafe {
        (
          Label::from_parts(head, &alloc),
          Label::from_parts(tail, &alloc),
        )
      });
      assert_eq!(drops.get(), len);
      alloc.assert_empty();
    }
  }
}

#[test]
fn components_only_move_into_room_that_is_there() {
  let alloc = BigAlloc::default();
  let (mut more, _) = Label::collect(0..9u64, &alloc).unwrap().into_parts();
  let mut label = Label::copy_of(&[1u64], &alloc).unwrap();
  assert!(catch_unwind(AssertUnwindSafe(|| label.append(&mut more, 0))).is_err());
  assert!(catch_unwind(AssertUnwindSafe(|| label.append(&mut more, 10))).is_err());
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
    for more in [usize::MAX, isize::MAX as usize, MOST, MOST - len + 1] {
      assert!(catch_unwind(AssertUnwindSafe(|| label.reserve(more))).is_err());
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
  label.reserve(MOST - 40).unwrap();
  assert_eq!(label.len(), 40);
  assert_eq!(label.as_ptr().align_offset(128), 0);
  let (mut head, _) = label.into_parts();
  let mut tail = Label::with_room(30, &alloc).unwrap();
  tail.append(&mut head, 10);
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
