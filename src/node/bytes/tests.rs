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
      for len in [0, 1, 9, LIST] {
        let smaller = list[..len].iter().filter(|x| **x < byte);
        assert_eq!(rank(&list, len, byte), smaller.count());
      }
    }
  }
}
