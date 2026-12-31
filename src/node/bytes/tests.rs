use super::*;
use std::{string::String, vec::Vec};

#[test]
fn types_are_told_apart() {
  fn is_byte<T>() -> bool {
    is::<T, u8>()
  }
  assert!(is_byte::<u8>());
  assert!(!is_byte::<i8>() && !is_byte::<bool>() && !is_byte::<&u8>());
  assert!(!is_byte::<String>() && !is_byte::<()>() && !is_byte::<[u8; 1]>());

  // A type that borrows from here.
  fn check<'a>(_: &'a str) {
    assert!(!is_byte::<&'a str>());
    assert!(!is::<Vec<&'a str>, Vec<&'static u8>>());
  }
  check(&String::from("local"));
}

#[test]
fn plain_values_fit_into_an_edge() {
  /// Small, and a copy of its bits is a clone. But two of them cannot be compared.
  #[derive(Clone, Copy)]
  struct Small(#[allow(dead_code, reason = "it has a size")] u8);

  fn check<V: Copy>() {
    assert!(is_plain::<V>());
    assert!(size_of::<V>() <= size_of::<u64>() && align_of::<V>() <= align_of::<u64>());
  }
  check::<()>();
  check::<bool>();
  check::<char>();
  check::<u8>();
  check::<u16>();
  check::<u32>();
  check::<u64>();
  check::<usize>();
  check::<i8>();
  check::<i16>();
  check::<i32>();
  check::<i64>();
  check::<isize>();
  check::<f32>();
  check::<f64>();
  assert!(!is_plain::<Small>() && !is_plain::<u128>() && !is_plain::<[u8; 0]>());
  assert!(!is_plain::<String>() && !is_plain::<Option<u32>>() && !is_plain::<&'static u8>());
}

#[test]
fn every_byte_has_its_place_in_a_list() {
  let mut list = [0u8; LIST];
  let step = if cfg!(miri) { 51 } else { 1 };
  for shift in (0..=255u8).step_by(step) {
    for (i, slot) in list.iter_mut().enumerate() {
      *slot = (i as u8).wrapping_mul(17).wrapping_add(shift);
    }
    // Twice in the list: only the first one counts.
    list[11] = list[3];
    for byte in 0..=255 {
      let expected = list.iter().position(|x| *x == byte).unwrap_or(LIST);
      assert_eq!(find(&list, byte), expected);
      assert_eq!(find_in_words(&list, byte), expected);
      for len in [0, 1, 9, LIST] {
        let smaller = list[..len].iter().filter(|x| **x < byte);
        assert_eq!(rank(&list, len, byte), smaller.count());
      }
    }
  }
}

#[test]
fn a_word_goes_on_with_zeros_behind_the_key() {
  let key: Vec<u8> = (1..=40).collect();
  for len in 1..=key.len() {
    for at in 0..len {
      let left = &key[at..len];
      let mut expected = [0; WORD];
      for (byte, slot) in left.iter().zip(&mut expected) {
        *slot = *byte;
      }
      assert_eq!(
        word(&key[..len], at).to_le_bytes(),
        expected,
        "{at} of {len}"
      );
    }
  }
  assert_eq!(word(&["no", "bytes"], 1), 0);
}

#[test]
fn two_keys_are_the_same_up_to_their_first_different_byte() {
  let key: Vec<u8> = (1..=40).collect();
  for len in 0..=key.len() {
    // The other one ends earlier or later, or not at the same time.
    for other in [&key[..len], &key[..], &key[..len / 2]] {
      let expected = len.min(other.len());
      assert_eq!(common_len(&key[..len], other), Some(expected));
      assert_eq!(common_len(other, &key[..len]), Some(expected));
    }
    for at in 0..len {
      let mut other = key[..len].to_vec();
      other[at] = 0;
      assert_eq!(common_len(&key[..len], &other), Some(at));
    }
  }
  assert_eq!(common_len(&["no"], &["bytes"]), None);
}

#[test]
fn non_static_types_exercise_is_transmute_without_false_positives() {
  use crate::unsync::Radix;

  #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
  struct BorrowedByte<'a>(u8, PhantomData<&'a u8>);

  fn check<'a>(local: &'a u8, other: &'a u8) {
    // Same size and `needs_drop == false` as plain / byte types, so `is<T, U>()`
    // bypasses the size/drop fast-path and executes the lifetime-widening transmute.
    const {
      assert!(size_of::<&u8>() == size_of::<usize>() && !mem::needs_drop::<&u8>());
      assert!(
        size_of::<PhantomData<&()>>() == size_of::<()>() && !mem::needs_drop::<PhantomData<&()>>()
      );
      assert!(
        size_of::<BorrowedByte<'_>>() == size_of::<u8>() && !mem::needs_drop::<BorrowedByte<'_>>()
      );
    }
    assert!(!is_plain::<&'a u8>());
    assert!(!is_plain::<PhantomData<&'a ()>>());
    assert!(!is_byte::<BorrowedByte<'a>>());

    // Live tries with non-`'static` values and components.
    let mut refs: Radix<u8, &'a u8> = Radix::new();
    refs.insert(b"a", local);
    refs.insert(b"ab", other);
    let snap = refs.clone();
    assert_eq!(refs.insert(b"a", other), Some(local));
    assert_eq!(snap.get(b"a"), Some(&local));
    assert!(!refs.shares_prefix(&snap, b"a"));
    assert_eq!(refs.remove(b"ab"), Some(other));

    let mut zsts: Radix<u8, PhantomData<&'a ()>> = Radix::new();
    zsts.insert(b"x", PhantomData);
    zsts.insert(b"xy", PhantomData);
    let zsnap = zsts.clone();
    assert_eq!(zsts.remove(b"x"), Some(PhantomData));
    assert_eq!(zsnap.len(), 2);

    let mut comps: Radix<BorrowedByte<'a>, u32> = Radix::new();
    let k1 = [BorrowedByte(1, PhantomData), BorrowedByte(2, PhantomData)];
    let k2 = [BorrowedByte(1, PhantomData), BorrowedByte(3, PhantomData)];
    comps.insert(&k1, 10);
    comps.insert(&k2, 20);
    assert_eq!(comps.get(&k1), Some(&10));
    assert_eq!(comps.remove(&k1), Some(10));
    assert_eq!(comps.get(&k2), Some(&20));
  }

  let a = 11u8;
  let b = 22u8;
  check(&a, &b);
}

#[test]
fn utf8_is_treated_as_byte_component() {
  assert!(is_byte::<Utf8>());
  for b in [0u8, b'a', 0xc3, 0xa9, 0xff] {
    assert_eq!(byte(&Utf8::new(b)), Some(b));
  }
  let s = Utf8::slice("hello world 0123456789");
  assert_eq!(word(s, 0).to_le_bytes(), *b"hello world 0123");
  assert_eq!(
    common_len(Utf8::slice("héllo"), Utf8::slice("hèllo")),
    Some(2)
  );
}

#[test]
fn find_handles_unaligned_byte_lists() {
  let mut buf = [0xAAu8; LIST + 16];
  let step = if cfg!(miri) { 17 } else { 1 };
  for offset in 0..16 {
    for i in 0..LIST {
      buf[offset + i] = (i as u8).wrapping_mul(13).wrapping_add(offset as u8);
    }
    let list: &[u8; LIST] = buf[offset..offset + LIST].try_into().unwrap();
    let check_byte = |byte: u8| {
      let expected = list.iter().position(|x| *x == byte).unwrap_or(LIST);
      assert_eq!(find(list, byte), expected, "offset={offset} byte={byte}");
      assert_eq!(
        find_in_words(list, byte),
        expected,
        "offset={offset} byte={byte}"
      );
      let smaller = list[..9].iter().filter(|x| **x < byte).count();
      assert_eq!(rank(list, 9, byte), smaller);
    };
    for byte in (0..=255u8).step_by(step) {
      check_byte(byte);
    }
    for hit in [list[0], list[8], list[LIST - 1]] {
      check_byte(hit);
    }
  }
}

#[test]
fn same_bits_covers_every_plain_type() {
  assert!(same_bits(&(), &()));
  assert!(same_bits(&true, &true) && !same_bits(&true, &false));
  assert!(same_bits(&'é', &'é') && !same_bits(&'é', &'è'));
  assert!(same_bits(&1u8, &1u8) && !same_bits(&1u8, &2u8));
  assert!(same_bits(&1u16, &1u16) && !same_bits(&1u16, &2u16));
  assert!(same_bits(&1u32, &1u32) && !same_bits(&1u32, &2u32));
  assert!(same_bits(&1u64, &1u64) && !same_bits(&1u64, &2u64));
  assert!(same_bits(&1usize, &1usize) && !same_bits(&1usize, &2usize));
  assert!(same_bits(&-1i8, &-1i8) && !same_bits(&-1i8, &1i8));
  assert!(same_bits(&-1i16, &-1i16) && !same_bits(&-1i16, &1i16));
  assert!(same_bits(&-1i32, &-1i32) && !same_bits(&-1i32, &1i32));
  assert!(same_bits(&-1i64, &-1i64) && !same_bits(&-1i64, &1i64));
  assert!(same_bits(&-1isize, &-1isize) && !same_bits(&-1isize, &1isize));
  assert!(same_bits(&f32::NAN, &f32::NAN) && !same_bits(&0.0f32, &-0.0f32));
  assert!(same_bits(&f64::NAN, &f64::NAN) && !same_bits(&0.0f64, &-0.0f64));
}
