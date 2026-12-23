use super::*;
use std::{alloc::Global, format, panic::catch_unwind, vec};

#[test]
fn every_ord_type_is_a_component() {
  fn check<C: Component<Key<Global> = Vec<C>, View = [C]>>(parts: &[C]) {
    assert!(!C::IS_CHECKED);
    C::check(parts);
    assert!(C::to_key(parts, &Global) == parts);
    assert!(C::into_key(parts.to_vec()) == parts);
    assert!(C::view(parts) == parts);
  }
  check(&[1u8, 2]);
  check(&['a', 'b']);
  check(&[String::from("a"), String::from("b")]);
  check(&[(1, "x"), (2, "y")]);
  assert_eq!(3u8.order(&2), Ordering::Greater);
}

#[test]
fn bytes_of_a_string_are_a_string_again() {
  for string in ["", "a", "é", "漢字", "a😀b"] {
    let parts = Utf8::slice(string);
    assert_eq!(parts.len(), string.len());
    assert_eq!(Utf8::as_bytes(parts), string.as_bytes());
    assert_eq!(Utf8::to_str(parts), Ok(string));
    Utf8::check(parts);
    assert_eq!(Utf8::view(parts), string);
    assert_eq!(Utf8::to_key(parts, &Global), string);
    assert_eq!(Utf8::into_key(parts.to_vec()), string);
  }
  assert_eq!(Utf8::new(b'a').order(&Utf8::new(0xc3)), Ordering::Less);
}

#[test]
fn half_a_character_is_no_key() {
  let half = &Utf8::slice("aé")[..2];
  assert!(Utf8::to_str(half).is_err());
  for refuses in [
    || Utf8::check(&Utf8::slice("aé")[..2]),
    || drop(Utf8::to_key(&Utf8::slice("aé")[..2], &Global)),
    || drop(Utf8::into_key(Utf8::slice("aé")[..2].to_vec())),
  ] {
    let error = catch_unwind(refuses).unwrap_err();
    let text = error.downcast_ref::<String>().unwrap();
    assert!(
      text.starts_with("a key of this trie is not UTF-8"),
      "{text}"
    );
  }
}

#[test]
fn debug_shows_letters_and_numbers() {
  assert_eq!(
    format!("{:?}", Utf8::slice("a\n é")),
    r"['a', '\n', ' ', 0xc3, 0xa9]"
  );
  assert_eq!(vec![Utf8::new(b'x'); 2], Utf8::slice("xx"));
}
