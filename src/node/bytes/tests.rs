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
