use super::*;
use std::{boxed::Box, string::String, vec, vec::Vec};

/// Walks `key` and turns each borrowed component into its owned form via
/// [`RadixKey::to_stored`] — the same shape the trie uses on `insert` — collecting the
/// owned components in walk order.
fn collect<K>(key: &K) -> Vec<K::Stored>
where
  K: RadixKey + ?Sized,
{
  key.components().map(K::to_stored).collect()
}

#[test]
fn slice_components_in_order() {
  let key: &[u8] = b"abc";
  assert_eq!(collect(key), vec![b'a', b'b', b'c']);
}

#[test]
fn vec_components_in_order() {
  let key: Vec<u8> = b"xyz".to_vec();
  assert_eq!(collect(&key), vec![b'x', b'y', b'z']);
}

#[test]
fn str_components_are_its_bytes() {
  let key = "ab€";
  assert_eq!(collect(key), key.bytes().map(Utf8::new).collect::<Vec<_>>());
  assert_eq!(collect(key), Utf8::slice(key));
}

/// `as_stored` gives what `components` gives one by one.
#[test]
fn both_forms_of_a_key_are_the_same() {
  fn check<K: RadixKey + ?Sized>(key: &K) {
    let components: Vec<K::Stored> = key.components().map(K::to_stored).collect();
    assert!(key.as_stored().expect("side by side") == components);
  }
  check(b"abc".as_slice());
  check(&b"abc".to_vec());
  check(b"abc");
  check(&[String::from("a"), String::from("b")]);
  check(Utf8::slice("aé"));
  check("aé");
  check(&String::from("aé"));
  check(&"aé");
  check(&&"aé");
  check(&&mut String::from("aé"));
  check(&std::borrow::Cow::Borrowed("aé"));
  check(&Box::<str>::from("aé"));
  check(&std::rc::Rc::<str>::from("aé"));
  check(&std::sync::Arc::<[u8]>::from(b"abc".as_slice()));
  check(c"abc");
  check(&std::ffi::CString::from(c"abc"));
  #[cfg(feature = "std")]
  {
    check(std::ffi::OsStr::new("aé"));
    check(&std::ffi::OsString::from("aé"));
  }

  // Components that do not lie side by side.
  assert!(5u32.as_stored().is_none());
  assert!(BorrowedKey::<_, String>::new(&["a"]).as_stored().is_none());
  #[cfg(feature = "std")]
  assert!(std::path::Path::new("a/b").as_stored().is_none());
}

#[test]
fn only_strings_are_text_by_their_type() {
  const {
    assert!(<str as RadixKey>::IS_TEXT && <String as RadixKey>::IS_TEXT);
    assert!(<&&str as RadixKey>::IS_TEXT && <Box<str> as RadixKey>::IS_TEXT);
    assert!(<std::borrow::Cow<'_, str> as RadixKey>::IS_TEXT);
    assert!(!<[Utf8] as RadixKey>::IS_TEXT && !<Vec<Utf8> as RadixKey>::IS_TEXT);
    assert!(!<[u8] as RadixKey>::IS_TEXT);
  }
}

#[test]
fn empty_keys_yield_no_components() {
  let empty_slice: &[u8] = &[];
  let empty_vec: Vec<u8> = Vec::new();
  assert!(empty_slice.components().next().is_none());
  assert!(empty_vec.components().next().is_none());
  assert!("".components().next().is_none());
}

#[test]
fn string_aliases_str() {
  let s = String::from("héllo");
  assert_eq!(collect(&s), collect("héllo"));
}

#[test]
fn array_and_box_slice_are_element_keyed() {
  let arr: [u8; 3] = [1, 2, 3];
  assert_eq!(collect(&arr), vec![1u8, 2, 3]);
  let bx: Box<[u8]> = vec![4u8, 5].into_boxed_slice();
  assert_eq!(collect(&bx), vec![4u8, 5]);
}

#[test]
fn cstr_keys_on_bytes_excluding_nul() {
  let cs = std::ffi::CString::new("abc").unwrap();
  assert_eq!(collect(cs.as_c_str()), vec![b'a', b'b', b'c']);
  assert_eq!(collect(&cs), vec![b'a', b'b', b'c']);
}

#[test]
fn unsigned_int_is_big_endian_and_order_preserving() {
  assert_eq!(collect(&0x0102_0304u32), vec![0x01u8, 0x02, 0x03, 0x04]);
  // component-lexicographic order matches numeric order.
  assert!(collect(&1u32) < collect(&2u32));
  assert!(collect(&255u32) < collect(&256u32));
}

#[test]
fn signed_int_is_order_preserving_across_zero() {
  // the flipped sign bit keeps negatives below non-negatives in byte order.
  assert!(collect(&i32::MIN) < collect(&-1i32));
  assert!(collect(&-1i32) < collect(&0i32));
  assert!(collect(&0i32) < collect(&1i32));
  assert!(collect(&1i32) < collect(&i32::MAX));
}

#[test]
fn integer_encoding_is_per_type_only() {
  // The byte encoding is injective + order-preserving only WITHIN one integer type;
  // it is NOT comparable across types or widths, so a numeric trie must be
  // homogeneous. These cross-type collisions / mis-orderings are the documented
  // contract, asserted here so the constraint stays explicit.
  assert_eq!(collect(&0i8), collect(&128u8)); // both [0x80]
  assert_eq!(collect(&-1i8), collect(&127u8)); // both [0x7f]
  assert!(collect(&256u16) < collect(&255u8)); // [0x01,0x00] < [0xff] — widths differ
}

#[cfg(feature = "std")]
#[test]
fn os_str_and_os_string_are_byte_keyed() {
  let os = std::ffi::OsStr::new("abc");
  assert_eq!(collect(os), b"abc".to_vec());
  let oss = std::ffi::OsString::from("xy");
  assert_eq!(collect(&oss), b"xy".to_vec());
}

#[cfg(feature = "std")]
#[test]
fn path_is_component_keyed() {
  use std::{
    ffi::OsString,
    path::{Path, PathBuf},
  };

  let want = vec![
    OsString::from("a"),
    OsString::from("b"),
    OsString::from("c"),
  ];
  assert_eq!(collect(Path::new("a/b/c")), want);
  assert_eq!(collect(&PathBuf::from("a/b/c")), want);
  // redundant separators and *interior* `.` normalize away (Path::components).
  assert_eq!(collect(Path::new("a//b/./c")), want);

  // Component keying (unlike byte keying): "a/b" is a prefix of "a/b/c" but the
  // components of "a/bc" differ from "a/b", so it is not an ancestor.
  let ab = collect(Path::new("a/b"));
  let abc = collect(Path::new("a/b/c"));
  assert!(abc.starts_with(&ab));
  assert_ne!(collect(Path::new("a/bc")), ab);
}

#[cfg(feature = "std")]
#[test]
fn path_leading_dot_and_parent_dir_are_preserved() {
  use std::path::Path;

  // Interior "." and redundant separators normalize away…
  assert_eq!(collect(Path::new("a/./b//c")), collect(Path::new("a/b/c")));
  // …but a LEADING "." is a CurDir component, so "./a" and "a" differ.
  assert_ne!(collect(Path::new("./a")), collect(Path::new("a")));
  assert_eq!(collect(Path::new(".")).len(), 1); // "." alone: one CurDir component
  // ".." is preserved as a ParentDir component (never resolved).
  assert_eq!(collect(Path::new("a/../b")).len(), 3); // a, "..", b
  assert_ne!(collect(Path::new("a/../b")), collect(Path::new("b")));
}

#[test]
fn walk_is_borrowed_and_to_owned_matches_compare() {
  // The walk yields borrowed components; `to_stored` produces the stored form, and
  // `compare(&to_stored(c), c)` must be `Equal` (the Consistency contract) for every
  // component. Check it component-by-component for a slice key (borrowed `&C`).
  let key: &[u8] = b"abc";
  for c in key.components() {
    let owned = <[u8] as RadixKey>::to_stored(c);
    assert_eq!(
      <[u8] as RadixKey>::compare(&owned, c),
      core::cmp::Ordering::Equal
    );
  }
  // `compare` orders a stored owned component against a walked one the same way
  // `Stored: Ord` orders two stored components.
  assert_eq!(
    <[u8] as RadixKey>::compare(&1u8, &2u8),
    core::cmp::Ordering::Less
  );
  assert_eq!(
    <[u8] as RadixKey>::compare(&2u8, &1u8),
    core::cmp::Ordering::Greater
  );
}

#[cfg(feature = "std")]
#[test]
fn path_walk_yields_borrowed_components_and_compare_bridges_osstr() {
  use core::cmp::Ordering;
  use std::{
    ffi::OsString,
    path::{Component, Path},
  };

  // `<Path as RadixKey>::Component<'_>` is a *borrowed* `std::path::Component` — the
  // walk is allocation-free; nothing is turned into an `OsString` until `to_stored`.
  let path = Path::new("a/b");
  let walked: Vec<Component<'_>> = path.components().collect();
  assert_eq!(walked.len(), 2);

  // `to_stored` is the sole allocation (the stored `OsString`), and `compare` bridges a
  // stored `OsString` against a walked `Component` through their common `OsStr`, so it
  // agrees with `OsString`'s `Ord` (stored-vs-stored) on the same components.
  for c in path.components() {
    let owned: OsString = <Path as RadixKey>::to_stored(c);
    assert_eq!(<Path as RadixKey>::compare(&owned, c), Ordering::Equal);
  }
  let a: OsString = <Path as RadixKey>::to_stored(Path::new("a").components().next().unwrap());
  let b_component = Path::new("b").components().next().unwrap();
  assert_eq!(
    <Path as RadixKey>::compare(&a, b_component),
    a.cmp(&b_component.as_os_str().to_os_string())
  );
  assert_eq!(<Path as RadixKey>::compare(&a, b_component), Ordering::Less);
}

#[test]
fn allocator_backed_sequences_are_keys() {
  use core::{
    alloc::{AllocError, Layout},
    ptr::NonNull,
  };
  use std::alloc::System;

  struct Local;

  // SAFETY: Local forwards all allocation requests to System unchanged.
  unsafe impl Allocator for Local {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
      System.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
      // SAFETY: The caller returns the original System block and layout.
      unsafe { System.deallocate(ptr, layout) }
    }
  }

  let mut key = Vec::new_in(Local);
  key.extend_from_slice(b"key");
  let boxed: Box<[u8], Local> = Box::new_in(*b"key", Local);
  assert_eq!(collect(&key), b"key");
  assert_eq!(collect(&boxed), b"key");
  let mut trie = crate::unsync::Radix::new();
  trie.insert(&key, 42);
  assert_eq!(trie.get(&boxed), Some(&42));
}

/// Walks a sized key without auto-deref coercion so wrapper impls (`&K`, `&mut K`,
/// `Cow`, `Box`, `Rc`, `Arc`) are exercised directly.
fn collect_sized<K: RadixKey>(key: &K) -> Vec<K::Stored> {
  key.components().map(K::to_stored).collect()
}

#[test]
fn reference_and_smart_pointer_keys_forward_transparently() {
  use std::{borrow::Cow, ffi::CString, rc::Rc};

  let mut str_trie = crate::unsync::Radix::new();
  let s: &str = "héllo";
  let sr: &&str = &s;
  let mut owned = String::from("héllo");
  let mr: &mut String = &mut owned;
  let cow_borrowed: Cow<'_, str> = Cow::Borrowed("héllo");
  let cow_owned: Cow<'_, str> = Cow::Owned(String::from("héllo"));
  let boxed_str: Box<str> = Box::from("héllo");
  let rc_str: Rc<str> = Rc::from("héllo");

  let expected = Utf8::slice("héllo");
  assert_eq!(collect_sized::<&str>(&s), expected);
  assert_eq!(collect_sized::<&&str>(&sr), expected);
  assert_eq!(collect_sized::<&mut String>(&mr), expected);
  assert_eq!(collect_sized(&cow_borrowed), expected);
  assert_eq!(collect_sized(&cow_owned), expected);
  assert_eq!(collect_sized(&boxed_str), expected);
  assert_eq!(collect_sized(&rc_str), expected);

  str_trie.insert(&boxed_str, 1u32);
  assert_eq!(str_trie.get(sr), Some(&1));
  assert!(str_trie.range("h"..="i").map(|(_, v)| *v).eq([1]));
  let srr: &&&str = &sr;
  assert_eq!(str_trie.get(srr), Some(&1));
  let rmr: &&mut String = &mr;
  assert_eq!(str_trie.get(rmr), Some(&1));
  assert_eq!(str_trie.get(&cow_borrowed), Some(&1));
  assert_eq!(str_trie.get(&cow_owned), Some(&1));
  assert_eq!(str_trie.get(&rc_str), Some(&1));

  #[cfg(target_has_atomic = "ptr")]
  {
    let arc_str: std::sync::Arc<str> = std::sync::Arc::from("héllo");
    assert_eq!(collect_sized(&arc_str), expected);
    assert_eq!(str_trie.get(&arc_str), Some(&1));
  }

  let mut byte_trie = crate::unsync::Radix::new();
  let mut arr = *b"bytes";
  let mut_slice: &mut [u8] = &mut arr;
  let cow_bytes_b: Cow<'_, [u8]> = Cow::Borrowed(b"bytes".as_slice());
  let cow_bytes_o: Cow<'_, [u8]> = Cow::Owned(b"bytes".to_vec());
  let boxed_bytes: Box<[u8]> = b"bytes".to_vec().into_boxed_slice();
  let rc_bytes: Rc<[u8]> = Rc::from(b"bytes".as_slice());
  let cow_cstr_b: Cow<'_, CStr> = Cow::Borrowed(c"bytes");
  let cow_cstr_o: Cow<'_, CStr> = Cow::Owned(CString::new("bytes").unwrap());
  let boxed_cstr: Box<CStr> = Box::from(c"bytes");
  let rc_cstr: Rc<CStr> = Rc::from(c"bytes");

  assert_eq!(collect_sized::<&mut [u8]>(&mut_slice), b"bytes");
  assert_eq!(collect_sized(&cow_bytes_b), b"bytes");
  assert_eq!(collect_sized(&cow_bytes_o), b"bytes");
  assert_eq!(collect_sized(&boxed_bytes), b"bytes");
  assert_eq!(collect_sized(&rc_bytes), b"bytes");
  assert_eq!(collect_sized(&cow_cstr_b), b"bytes");
  assert_eq!(collect_sized(&cow_cstr_o), b"bytes");
  assert_eq!(collect_sized(&boxed_cstr), b"bytes");
  assert_eq!(collect_sized(&rc_cstr), b"bytes");

  byte_trie.insert(&rc_bytes, 2u32);
  let rmut: &&mut [u8] = &mut_slice;
  assert_eq!(byte_trie.get(rmut), Some(&2));
  assert_eq!(byte_trie.get(&cow_bytes_b), Some(&2));
  assert_eq!(byte_trie.get(&cow_bytes_o), Some(&2));
  assert_eq!(byte_trie.get(&boxed_bytes), Some(&2));
  assert_eq!(byte_trie.get(&cow_cstr_b), Some(&2));
  assert_eq!(byte_trie.get(&cow_cstr_o), Some(&2));
  assert_eq!(byte_trie.get(&boxed_cstr), Some(&2));
  assert_eq!(byte_trie.get(&rc_cstr), Some(&2));

  #[cfg(target_has_atomic = "ptr")]
  {
    let arc_bytes: std::sync::Arc<[u8]> = std::sync::Arc::from(b"bytes".as_slice());
    let arc_cstr: std::sync::Arc<CStr> = std::sync::Arc::from(c"bytes");
    assert_eq!(collect_sized(&arc_bytes), b"bytes");
    assert_eq!(collect_sized(&arc_cstr), b"bytes");
    assert_eq!(byte_trie.get(&arc_bytes), Some(&2));
    assert_eq!(byte_trie.get(&arc_cstr), Some(&2));
  }
}

#[cfg(feature = "std")]
#[test]
fn std_smart_pointer_keys_forward_transparently() {
  use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    rc::Rc,
  };

  let mut path_trie = crate::unsync::Radix::new();
  let bx_path: Box<Path> = Box::from(Path::new("a/b/c"));
  let rc_path: Rc<Path> = Rc::from(Path::new("a/b/c"));
  let cow_path_b: Cow<'_, Path> = Cow::Borrowed(Path::new("a/b/c"));
  let cow_path_o: Cow<'_, Path> = Cow::Owned(PathBuf::from("a/b/c"));
  path_trie.insert(&bx_path, 10u32);
  assert_eq!(path_trie.get(&rc_path), Some(&10));
  assert_eq!(path_trie.get(&cow_path_b), Some(&10));
  assert_eq!(path_trie.get(&cow_path_o), Some(&10));
  assert_eq!(path_trie.get(Path::new("a/b/c")), Some(&10));

  let mut os_trie = crate::unsync::Radix::new();
  let bx_os: Box<OsStr> = Box::from(OsStr::new("seg"));
  let rc_os: Rc<OsStr> = Rc::from(OsStr::new("seg"));
  let cow_os_b: Cow<'_, OsStr> = Cow::Borrowed(OsStr::new("seg"));
  let cow_os_o: Cow<'_, OsStr> = Cow::Owned(OsString::from("seg"));
  os_trie.insert(&bx_os, 20u32);
  assert_eq!(os_trie.get(&rc_os), Some(&20));
  assert_eq!(os_trie.get(&cow_os_b), Some(&20));
  assert_eq!(os_trie.get(&cow_os_o), Some(&20));
  assert_eq!(os_trie.get(OsStr::new("seg")), Some(&20));

  #[cfg(target_has_atomic = "ptr")]
  {
    let arc_path: std::sync::Arc<Path> = std::sync::Arc::from(Path::new("a/b/c"));
    let arc_os: std::sync::Arc<OsStr> = std::sync::Arc::from(OsStr::new("seg"));
    assert_eq!(path_trie.get(&arc_path), Some(&10));
    assert_eq!(os_trie.get(&arc_os), Some(&20));
  }
}

#[test]
fn borrowed_key_zero_turbofish_across_owned_component_types() {
  use std::{borrow::Cow, ffi::CString, rc::Rc};

  // String components + all operations + &BorrowedKey composition + Cow/Box/Arc/String slices.
  let mut str_trie: crate::unsync::Radix<String, u32> = crate::unsync::Radix::new();
  let empty_slice: &[&str] = &[];
  assert_eq!(str_trie.insert(BorrowedKey::new(empty_slice), 0), None);
  assert_eq!(str_trie.insert(BorrowedKey::new(&["api"]), 1), None);
  assert_eq!(str_trie.insert(BorrowedKey::new(&["api", "v1"]), 2), None);
  assert_eq!(
    str_trie.insert(BorrowedKey::new(&["api", "v1", "users"]), 3),
    None
  );
  assert_eq!(
    str_trie.insert(BorrowedKey::new(&["api", "v1", "posts"]), 4),
    None
  );
  assert_eq!(str_trie.insert(BorrowedKey::new(&["api", "v2"]), 5), None);

  assert_eq!(str_trie.get(BorrowedKey::new(empty_slice)), Some(&0));
  assert_eq!(str_trie.get(BorrowedKey::new(&["api", "v1"])), Some(&2));
  assert!(str_trie.contains(BorrowedKey::new(&["api", "v1", "users"])));
  assert!(!str_trie.contains(BorrowedKey::new(&["api", "v3"])));

  // Composition with `impl RadixKey for &K`.
  let bk = BorrowedKey::new(&["api", "v1", "users"]);
  let rbk = &bk;
  assert_eq!(str_trie.get(rbk), Some(&3));

  // Deref element slices: Cow, Box<str>, String, Arc<str>.
  let cow_key = [Cow::Borrowed("api"), Cow::Owned(String::from("v1"))];
  assert_eq!(str_trie.get(BorrowedKey::new(&cow_key)), Some(&2));
  let box_key = [Box::<str>::from("api"), Box::<str>::from("v1")];
  assert_eq!(str_trie.get(BorrowedKey::new(&box_key)), Some(&2));
  let owned_key = [String::from("api"), String::from("v1")];
  assert_eq!(str_trie.get(BorrowedKey::new(&owned_key)), Some(&2));
  #[cfg(target_has_atomic = "ptr")]
  {
    let arc_key = [
      std::sync::Arc::<str>::from("api"),
      std::sync::Arc::<str>::from("v1"),
    ];
    assert_eq!(str_trie.get(BorrowedKey::new(&arc_key)), Some(&2));
  }

  // Ancestors, prefix walks, range queries, removal, delete_prefix.
  assert_eq!(
    str_trie.get_ancestor(BorrowedKey::new(&["api", "v1", "missing"])),
    Some(&2)
  );
  assert_eq!(
    str_trie.strict_ancestor(BorrowedKey::new(&["api", "v1"])),
    Some(&1)
  );
  assert!(str_trie.has_ancestor(BorrowedKey::new(&["api", "v9"])));
  assert!(
    str_trie
      .descendants_inclusive(BorrowedKey::new(&["api", "v1"]))
      .copied()
      .eq([2, 4, 3])
  );
  assert!(
    str_trie
      .walk_prefix(BorrowedKey::new(&["api", "v1"]))
      .map(|(_, v)| *v)
      .eq([2, 4, 3])
  );
  let lo = BorrowedKey::new(&["api", "v1"]);
  let hi = BorrowedKey::new(&["api", "v2"]);
  assert!(str_trie.range(lo..hi).map(|(_, v)| *v).eq([2, 4, 3]));
  assert!(
    str_trie
      .range(lo..=hi)
      .rev()
      .map(|(_, v)| *v)
      .eq([5, 3, 4, 2])
  );
  assert!(
    str_trie
      .range::<BorrowedKey<_, _>, _>((
        core::ops::Bound::Included(lo),
        core::ops::Bound::Excluded(hi),
      ))
      .map(|(_, v)| *v)
      .eq([2, 4, 3])
  );
  assert_eq!(
    str_trie.remove(BorrowedKey::new(&["api", "v1", "posts"])),
    Some(4)
  );
  assert_eq!(str_trie.delete_prefix(BorrowedKey::new(&["api", "v1"])), 2);
  assert!(!str_trie.contains(BorrowedKey::new(&["api", "v1"])));
  assert_eq!(str_trie.get(BorrowedKey::new(&["api", "v2"])), Some(&5));

  // Box<str> and Rc<str> components.
  let mut box_trie: crate::unsync::Radix<Box<str>, u32> = crate::unsync::Radix::new();
  box_trie.insert(BorrowedKey::new(&["api", "v1"]), 11);
  assert_eq!(box_trie.get(BorrowedKey::new(&["api", "v1"])), Some(&11));
  assert_eq!(box_trie.get(BorrowedKey::new(&cow_key)), Some(&11));

  let mut rc_trie: crate::unsync::Radix<Rc<str>, u32> = crate::unsync::Radix::new();
  rc_trie.insert(BorrowedKey::new(&["api", "v1"]), 12);
  assert_eq!(rc_trie.get(BorrowedKey::new(&["api", "v1"])), Some(&12));

  // Arc<str> and Arc<[u8]> components.
  #[cfg(target_has_atomic = "ptr")]
  {
    let mut arc_trie: crate::unsync::Radix<std::sync::Arc<str>, u32> = crate::unsync::Radix::new();
    arc_trie.insert(BorrowedKey::new(&["api", "v1"]), 13);
    assert_eq!(arc_trie.get(BorrowedKey::new(&["api", "v1"])), Some(&13));

    let mut arc_bytes: crate::unsync::Radix<std::sync::Arc<[u8]>, u32> =
      crate::unsync::Radix::new();
    arc_bytes.insert(BorrowedKey::new(&[b"api".as_slice(), b"v1".as_slice()]), 14);
    assert_eq!(
      arc_bytes.get(BorrowedKey::new(&[b"api".as_slice(), b"v1".as_slice()])),
      Some(&14)
    );
  }

  // Vec<u8>, Box<[u8]>, Rc<[u8]>, CString, Box<CStr>.
  let byte_parts = [b"api".as_slice(), b"v1".as_slice()];
  let mut vec_u8: crate::unsync::Radix<Vec<u8>, u32> = crate::unsync::Radix::new();
  vec_u8.insert(BorrowedKey::new(&byte_parts), 15);
  assert_eq!(vec_u8.get(BorrowedKey::new(&byte_parts)), Some(&15));

  let mut box_u8: crate::unsync::Radix<Box<[u8]>, u32> = crate::unsync::Radix::new();
  box_u8.insert(BorrowedKey::new(&byte_parts), 16);
  assert_eq!(box_u8.get(BorrowedKey::new(&byte_parts)), Some(&16));

  let mut rc_u8: crate::unsync::Radix<Rc<[u8]>, u32> = crate::unsync::Radix::new();
  rc_u8.insert(BorrowedKey::new(&byte_parts), 17);
  assert_eq!(rc_u8.get(BorrowedKey::new(&byte_parts)), Some(&17));

  let mut cstr_trie: crate::unsync::Radix<CString, u32> = crate::unsync::Radix::new();
  cstr_trie.insert(BorrowedKey::new(&[c"api", c"v1"]), 18);
  assert_eq!(cstr_trie.get(BorrowedKey::new(&[c"api", c"v1"])), Some(&18));

  let mut box_cstr_trie: crate::unsync::Radix<Box<CStr>, u32> = crate::unsync::Radix::new();
  box_cstr_trie.insert(BorrowedKey::new(&[c"api", c"v1"]), 19);
  assert_eq!(
    box_cstr_trie.get(BorrowedKey::new(&[c"api", c"v1"])),
    Some(&19)
  );

  // Custom owned component type with an inherent `borrow` method to verify UFCS dispatch.
  #[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
  struct Segment(String);

  impl Segment {
    fn borrow(&self) -> usize {
      self.0.len()
    }
  }

  impl Borrow<str> for Segment {
    fn borrow(&self) -> &str {
      self.0.as_str()
    }
  }

  impl From<&str> for Segment {
    fn from(s: &str) -> Self {
      Self(String::from(s))
    }
  }

  assert_eq!(Segment::from("svc").borrow(), 3);
  let mut custom_trie: crate::unsync::Radix<Segment, u32> = crate::unsync::Radix::new();
  custom_trie.insert(BorrowedKey::new(&["svc", "auth"]), 20);
  assert_eq!(
    custom_trie.get(BorrowedKey::new(&["svc", "auth"])),
    Some(&20)
  );
}

#[cfg(feature = "std")]
#[test]
fn borrowed_key_zero_turbofish_std_owned_components() {
  use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
  };

  let paths = [Path::new("api"), Path::new("v1")];
  let mut path_trie: crate::unsync::Radix<PathBuf, u32> = crate::unsync::Radix::new();
  path_trie.insert(BorrowedKey::new(&paths), 1);
  assert_eq!(path_trie.get(BorrowedKey::new(&paths)), Some(&1));

  let mut box_path_trie: crate::unsync::Radix<Box<Path>, u32> = crate::unsync::Radix::new();
  box_path_trie.insert(BorrowedKey::new(&paths), 2);
  assert_eq!(box_path_trie.get(BorrowedKey::new(&paths)), Some(&2));

  let os_parts = [OsStr::new("api"), OsStr::new("v1")];
  let mut os_trie: crate::unsync::Radix<OsString, u32> = crate::unsync::Radix::new();
  os_trie.insert(BorrowedKey::new(&os_parts), 3);
  assert_eq!(os_trie.get(BorrowedKey::new(&os_parts)), Some(&3));

  let mut box_os_trie: crate::unsync::Radix<Box<OsStr>, u32> = crate::unsync::Radix::new();
  box_os_trie.insert(BorrowedKey::new(&os_parts), 4);
  assert_eq!(box_os_trie.get(BorrowedKey::new(&os_parts)), Some(&4));
}

#[test]
fn borrowed_key_and_iter_traits_and_auto_traits() {
  use core::cell::Cell;
  use std::hash::{DefaultHasher, Hash, Hasher};

  // Implements none of Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Default, Send, Sync.
  struct Opaque(PhantomData<*const ()>);

  const STATIC_EMPTY: &BorrowedKey<&str, Opaque> = BorrowedKey::new(&[]);
  const STATIC_KEY: &BorrowedKey<&str, Opaque> = BorrowedKey::new(&["api", "v1"]);
  const _: () = {
    let empty_len = STATIC_EMPTY.len();
    assert!(STATIC_EMPTY.is_empty());
    assert!(empty_len == 0);
    assert!(STATIC_EMPTY.as_slice().is_empty());
    assert!(!STATIC_KEY.is_empty());
    assert!(STATIC_KEY.len() == 2);
    assert!(STATIC_KEY.as_slice().len() == 2);
  };

  // Auto-trait probe: `Send` and `Sync` depend only on `B`, never on `C`.
  struct Traits<T: ?Sized>(PhantomData<T>);
  trait Fallback {
    const SEND: bool = false;
    const SYNC: bool = false;
  }
  impl<T: ?Sized> Fallback for Traits<T> {}
  impl<T: ?Sized + Send> Traits<T> {
    const SEND: bool = true;
  }
  impl<T: ?Sized + Sync> Traits<T> {
    const SYNC: bool = true;
  }

  const _: () = {
    assert!(Traits::<BorrowedKey<&str, Rc<str>>>::SEND);
    assert!(Traits::<BorrowedKey<&str, Rc<str>>>::SYNC);
    assert!(Traits::<&BorrowedKey<&str, Rc<str>>>::SEND);
    assert!(Traits::<&BorrowedKey<&str, Rc<str>>>::SYNC);
    assert!(Traits::<BorrowedKey<&str, Opaque>>::SEND);
    assert!(Traits::<BorrowedKey<&str, Opaque>>::SYNC);
    assert!(Traits::<&BorrowedKey<&str, Opaque>>::SEND);
    assert!(Traits::<&BorrowedKey<&str, Opaque>>::SYNC);
    assert!(!Traits::<BorrowedKey<&Cell<u8>, String>>::SEND);
    assert!(!Traits::<BorrowedKey<&Cell<u8>, String>>::SYNC);
  };

  fn assert_copy<T: Copy>(v: T) -> (T, T) {
    (v, v)
  }
  fn assert_clone<T: Clone>(v: &T) -> T {
    v.clone()
  }

  let a: &BorrowedKey<&str, Opaque> = BorrowedKey::new(&["api", "v1"]);
  let b: &BorrowedKey<&str, Opaque> = ["api", "v1"].as_slice().into();
  let c: &BorrowedKey<&str, Opaque> = BorrowedKey::new(&["api", "v2"]);
  let empty: &BorrowedKey<&str, Opaque> = Default::default();

  let (copied1, copied2) = assert_copy(a);
  let cloned = assert_clone(&a);
  assert_eq!(copied1, copied2);
  assert_eq!(cloned, b);
  let slice_ref: &[&str] = a.as_ref();
  assert_eq!(slice_ref, &["api", "v1"]);
  assert!(empty.is_empty());
  assert_eq!(std::format!("{a:?}"), r#"BorrowedKey(["api", "v1"])"#);

  assert_eq!(a, b);
  assert_ne!(a, c);
  assert!(empty < a);
  assert!(a < c);
  assert_eq!(a.partial_cmp(c), Some(Ordering::Less));
  assert_eq!(a.cmp(c), Ordering::Less);

  let hash_of = |key: &BorrowedKey<&str, Opaque>| {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
  };
  assert_eq!(hash_of(a), hash_of(b));

  // BorrowedKeyIter: Clone works even when `B` is `!Clone`; test full iterator protocol.
  #[derive(Debug)]
  struct NonCloneDeref(String);
  impl Deref for NonCloneDeref {
    type Target = str;
    fn deref(&self) -> &str {
      self.0.as_str()
    }
  }

  let elems = [
    NonCloneDeref(String::from("a")),
    NonCloneDeref(String::from("b")),
    NonCloneDeref(String::from("c")),
    NonCloneDeref(String::from("d")),
    NonCloneDeref(String::from("e")),
    NonCloneDeref(String::from("f")),
  ];
  let key: &BorrowedKey<NonCloneDeref, String> = BorrowedKey::new(&elems);
  const fn as_slice_in_const<'a, B>(it: &BorrowedKeyIter<'a, B>) -> &'a [B] {
    it.as_slice()
  }

  let mut iter = key.components();
  assert_eq!(as_slice_in_const(&iter).len(), 6);
  let mut cloned_iter = iter.clone();
  assert!(std::format!("{iter:?}").contains("BorrowedKeyIter"));
  assert_eq!(iter.len(), 6);
  assert_eq!(iter.size_hint(), (6, Some(6)));
  assert_eq!(iter.next(), Some("a"));
  assert_eq!(iter.as_slice().len(), 5);
  assert_eq!(iter.next_back(), Some("f"));
  assert_eq!(iter.as_slice().len(), 4);
  assert_eq!(iter.len(), 4);

  // `fold` and `rfold` on partially consumed iterators yield only remaining elements.
  let folded: Vec<&str> = iter.clone().fold(Vec::new(), |mut acc, s| {
    acc.push(s);
    acc
  });
  assert_eq!(folded, vec!["b", "c", "d", "e"]);
  let rfolded: Vec<&str> = iter.clone().rfold(Vec::new(), |mut acc, s| {
    acc.push(s);
    acc
  });
  assert_eq!(rfolded, vec!["e", "d", "c", "b"]);

  assert_eq!(iter.nth(1), Some("c"));
  assert_eq!(iter.as_slice().len(), 2);
  assert_eq!(iter.nth_back(1), Some("d"));
  assert!(iter.as_slice().is_empty());
  assert_eq!(iter.next(), None);
  assert_eq!(iter.next(), None); // FusedIterator
  assert_eq!(iter.next_back(), None);
  assert_eq!(iter.nth(usize::MAX), None);
  assert_eq!(iter.nth_back(usize::MAX), None);

  assert_eq!(cloned_iter.clone().count(), 6);
  assert_eq!(cloned_iter.clone().last(), Some("f"));
  assert_eq!(cloned_iter.clone().nth(2), Some("c"));
  assert_eq!(cloned_iter.nth_back(2), Some("d"));
  assert_eq!(cloned_iter.nth(usize::MAX), None);
  assert_eq!(cloned_iter.len(), 0);
  assert!(cloned_iter.as_slice().is_empty());

  // `as_slice()` returns `&'a [B]` that can outlive the iterator itself.
  let detached_slice: &[NonCloneDeref] = {
    let mut tmp = key.components();
    assert_eq!(tmp.next(), Some("a"));
    tmp.as_slice()
  };
  assert_eq!(detached_slice.len(), 5);
  assert_eq!(detached_slice[0].0, "b");
}

#[test]
fn all_integer_types_preserve_numeric_order() {
  use std::collections::BTreeMap;

  fn check_int<T>(samples: &[T])
  where
    T: RadixKey<Stored = u8> + Ord + Copy + core::fmt::Debug,
  {
    let mut sorted = samples.to_vec();
    sorted.sort();
    sorted.dedup();
    for pair in sorted.windows(2) {
      assert!(
        collect(&pair[0]) < collect(&pair[1]),
        "encoding broke order for {:?} < {:?}",
        pair[0],
        pair[1]
      );
    }

    let mut u_trie: crate::unsync::Radix<u8, usize> = crate::unsync::Radix::new();
    let mut s_txn = crate::sync::Radix::<u8, usize>::new().txn();
    let mut model: BTreeMap<T, usize> = BTreeMap::new();
    for (idx, &k) in samples.iter().enumerate() {
      u_trie.insert(&k, idx);
      s_txn.insert(&k, idx);
      model.insert(k, idx);
    }
    let s_trie = s_txn.commit();

    let expected_vals: Vec<usize> = model.values().copied().collect();
    assert!(u_trie.values().copied().eq(expected_vals.iter().copied()));
    assert!(s_trie.values().copied().eq(expected_vals.iter().copied()));

    for (&k, &v) in &model {
      assert_eq!(u_trie.get(&k), Some(&v));
      assert_eq!(s_trie.get(&k), Some(&v));
    }

    if sorted.len() >= 4 {
      let lo = sorted[1];
      let hi = sorted[sorted.len() - 2];
      let want: Vec<usize> = model.range(lo..=hi).map(|(_, &v)| v).collect();
      let got_u: Vec<usize> = u_trie.values_range(lo..=hi).copied().collect();
      let got_s: Vec<usize> = s_trie.range(lo..=hi).map(|(_, &v)| v).collect();
      assert_eq!(got_u, want);
      assert_eq!(got_s, want);
    }
  }

  check_int(&[u8::MAX, 128, 127, 1, 0]);
  check_int(&[u16::MAX, 256, 255, 1, 0]);
  check_int(&[u32::MAX, 0x0102_0304, 65_536, 256, 255, 1, 0]);
  check_int(&[u64::MAX, 1 << 40, 1 << 16, 256, 255, 1, 0]);
  check_int(&[u128::MAX, 1 << 96, 1 << 64, 1 << 32, 256, 255, 1, 0]);

  check_int(&[i8::MAX, 1, 0, -1, i8::MIN]);
  check_int(&[i16::MAX, 256, 255, 1, 0, -1, -256, -257, i16::MIN]);
  check_int(&[i32::MAX, 65_536, 256, 1, 0, -1, -256, -65_536, i32::MIN]);
  check_int(&[i64::MAX, 1 << 40, 256, 1, 0, -1, -256, -(1 << 40), i64::MIN]);
  check_int(&[
    i128::MAX,
    1 << 96,
    1 << 64,
    256,
    1,
    0,
    -1,
    -256,
    -(1 << 64),
    -(1 << 96),
    i128::MIN,
  ]);
}

#[test]
fn all_text_wrappers_set_is_text() {
  use std::{borrow::Cow, rc::Rc};

  const {
    assert!(<str as RadixKey>::IS_TEXT);
    assert!(<&str as RadixKey>::IS_TEXT);
    assert!(<&&str as RadixKey>::IS_TEXT);
    assert!(<&mut str as RadixKey>::IS_TEXT);
    assert!(<String as RadixKey>::IS_TEXT);
    assert!(<&mut String as RadixKey>::IS_TEXT);
    assert!(<Box<str> as RadixKey>::IS_TEXT);
    assert!(<Rc<str> as RadixKey>::IS_TEXT);
    assert!(<Cow<'_, str> as RadixKey>::IS_TEXT);
    #[cfg(target_has_atomic = "ptr")]
    assert!(<std::sync::Arc<str> as RadixKey>::IS_TEXT);

    assert!(!<[Utf8] as RadixKey>::IS_TEXT);
    assert!(!<Vec<Utf8> as RadixKey>::IS_TEXT);
    assert!(!<Box<[Utf8]> as RadixKey>::IS_TEXT);
    assert!(!<Rc<[Utf8]> as RadixKey>::IS_TEXT);
    assert!(!<[u8] as RadixKey>::IS_TEXT);
    assert!(!<u64 as RadixKey>::IS_TEXT);
    #[cfg(feature = "std")]
    {
      assert!(!<std::path::Path as RadixKey>::IS_TEXT);
      assert!(!<std::ffi::OsStr as RadixKey>::IS_TEXT);
    }
  }
}

#[cfg(feature = "std")]
#[test]
fn path_and_pathbuf_full_operations_and_edge_cases() {
  use crate::Scratch;
  use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
  };

  let mut u_trie: crate::unsync::Radix<OsString, u32> = crate::unsync::Radix::new();
  let mut s_txn = crate::sync::Radix::<OsString, u32>::new().txn();
  let mut model: BTreeMap<Vec<OsString>, u32> = BTreeMap::new();

  let entries: &[(&str, u32)] = &[
    ("", 0),
    (".", 1),
    ("./a", 2),
    ("a", 3),
    ("a/b", 4),
    ("a/b/c", 5),
    ("a/b/d", 6),
    ("a/bc", 7),
    ("a/../b", 8),
    ("/abs/one", 9),
    ("/abs/two", 10),
  ];
  for &(raw, val) in entries {
    let p = Path::new(raw);
    let pb = PathBuf::from(raw);
    assert_eq!(u_trie.insert(p, val), None);
    assert_eq!(s_txn.insert(&pb, val), None);
    model.insert(collect(p), val);
  }

  // Interior `.` and redundant separators normalize to the same components as `"a/b"`.
  assert_eq!(u_trie.insert(Path::new("a//b/./"), 40), Some(4));
  assert_eq!(s_txn.insert(Path::new("a//b/./"), 40), Some(4));
  model.insert(collect(Path::new("a/b")), 40);

  let s_trie = s_txn.commit();

  // Exact lookups, ancestors, prefix walks, descendants, ranges, scans.
  for &(raw, _) in entries {
    let p = Path::new(raw);
    let want = model.get(&collect(p));
    assert_eq!(u_trie.get(p), want);
    assert_eq!(s_trie.get(p), want);
  }
  assert_eq!(u_trie.get_ancestor(Path::new("a/b/missing")), Some(&40));
  assert_eq!(u_trie.strict_ancestor(Path::new("a/b/c")), Some(&40));
  assert_eq!(s_trie.get_ancestor(Path::new("a/bc/deep")), Some(&7));

  let ab_prefix = collect(Path::new("a/b"));
  let want_prefix: Vec<u32> = model
    .iter()
    .filter(|(k, _)| k.starts_with(&ab_prefix))
    .map(|(_, &v)| v)
    .collect();
  assert!(
    u_trie
      .walk_prefix(Path::new("a/b"))
      .map(|(_, &v)| v)
      .eq(want_prefix.iter().copied())
  );
  assert!(
    s_trie
      .descendants_inclusive(Path::new("a/b"))
      .copied()
      .eq(want_prefix.iter().copied())
  );
  assert!(
    u_trie
      .walk_prefix_strict(Path::new("a/b"))
      .map(|(_, &v)| v)
      .eq([5, 6])
  );
  assert!(u_trie.descendants(Path::new("a/b")).copied().eq([5, 6]));

  // Range and Scan with `Path` bounds (including mid-edge divergence on `/abs/m`).
  let lo = Path::new("a/b");
  let hi = Path::new("a/bc");
  let want_range: Vec<u32> = model
    .range(collect(lo)..=collect(hi))
    .map(|(_, &v)| v)
    .collect();
  assert!(
    u_trie
      .range(lo..=hi)
      .map(|(_, &v)| v)
      .eq(want_range.iter().copied())
  );
  assert!(
    s_trie
      .values_range(lo..=hi)
      .copied()
      .eq(want_range.iter().copied())
  );
  let mut scratch = Scratch::new();
  let mut scan = u_trie.scan(lo..=hi, &mut scratch).unwrap();
  let mut scanned = Vec::new();
  while let Some((_, &v)) = scan.try_next().unwrap() {
    scanned.push(v);
  }
  assert_eq!(scanned, want_range);
  drop(scan);

  // Removals preserve snapshots and match model.
  let snap = u_trie.clone();
  assert_eq!(u_trie.remove(Path::new("a/b/c")), Some(5));
  assert_eq!(u_trie.remove_descendants(Path::new("a/b")), 1);
  assert_eq!(u_trie.delete_prefix(Path::new("/abs")), 2);
  let drained = u_trie.drain_prefix(Path::new("a"));
  assert_eq!(drained, [3, 8, 40, 7]);
  assert_eq!(snap.len(), model.len());
  assert_eq!(snap.get(Path::new("a/b/c")), Some(&5));
}
