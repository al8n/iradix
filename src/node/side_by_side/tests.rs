use super::*;
use proptest::prelude::*;

/// Edits for this kind of components and values.
fn edits(kind: u8) -> impl Strategy<Value = Vec<u8>> {
  let len = if cfg!(miri) { 120 } else { 1500 };
  prop::collection::vec(any::<u8>(), 0..len).prop_map(move |mut data| {
    data.insert(0, kind);
    data
  })
}

proptest! {
  #![proptest_config(ProptestConfig {
    cases: if cfg!(miri) { 4 } else { ProptestConfig::default().cases },
    ..ProptestConfig::default()
  })]

  #[test]
  fn bytes_and_plain_values(data in edits(0)) {
    run(&data);
  }

  #[test]
  fn bytes_and_values_with_a_destructor(data in edits(1)) {
    run(&data);
  }

  #[test]
  fn components_without_a_destructor(data in edits(2)) {
    run(&data);
  }

  #[test]
  fn components_with_a_destructor(data in edits(3)) {
    run(&data);
  }

  #[test]
  fn bytes_of_strings(data in edits(4)) {
    run(&data);
  }
}
