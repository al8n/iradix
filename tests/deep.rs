//! Keys that are nested in each other, so deep that a function which calls itself
//! once for each level would overflow the stack.

use iradix::{sync, unsync};

const DEPTH: usize = if cfg!(miri) { 60 } else { 5000 };

fn on_a_small_stack(run: fn()) {
  std::thread::Builder::new()
    .stack_size(256 * 1024)
    .spawn(run)
    .unwrap()
    .join()
    .unwrap();
}

/// The same edits for both faces. `$freeze` makes a snapshot of a trie, and `$thaw` a
/// trie that shares all nodes with a snapshot.
macro_rules! check {
  ($new:expr, $freeze:expr, $thaw:expr) => {{
    let key = vec![b'a'; DEPTH];
    let (deepest, above, first) = (&key[..], &key[..DEPTH - 1], &key[..1]);

    let mut trie = $new;
    for len in (1..=DEPTH).rev() {
      assert_eq!(trie.insert(&key[..len], len), None);
    }
    drop(trie);
    let mut trie = $new;
    for len in 1..=DEPTH {
      assert_eq!(trie.insert(&key[..len], len), None);
    }
    assert_eq!(trie.get(deepest), Some(&DEPTH));

    // Every edit at the deep end, once with a snapshot that shares all nodes.
    for is_shared in [true, false] {
      let snapshot = is_shared.then(|| $freeze(&mut trie));
      assert_eq!(trie.insert(deepest, 1), Some(DEPTH));
      assert_eq!(trie.remove(deepest), Some(1));
      assert_eq!(trie.insert(deepest, 2), None);
      assert!(trie.delete_exact(above));
      trie.upsert_with(above, |old| old.or(Some(DEPTH - 1)));
      trie.upsert_with(deepest, |old| old.map(|_| DEPTH));
      assert_eq!(trie.len(), DEPTH);
      assert_eq!(trie.drain_prefix(deepest), [DEPTH]);
      assert_eq!(trie.insert(deepest, DEPTH), None);
      assert_eq!(trie.remove_descendants(above), 1);
      assert_eq!(trie.insert(deepest, DEPTH), None);
      assert_eq!(trie.values().next_back(), Some(&DEPTH));
      if let Some(snapshot) = snapshot {
        assert_eq!(snapshot.len(), DEPTH);
      }
    }

    // The bulk removals at the shallow end take the whole depth.
    let snapshot = $freeze(&mut trie);
    drop(trie);
    let mut trie = $thaw(&snapshot);
    assert_eq!(trie.drain_descendants(first).len(), DEPTH - 1);
    assert_eq!(trie.len(), 1);
    let mut trie = $thaw(&snapshot);
    assert_eq!(trie.delete_prefix(first), DEPTH);
    assert!(trie.is_empty());
    let mut trie = $thaw(&snapshot);
    assert_eq!(trie.walk_prefix(above).count(), 2);
    assert_eq!(trie.ancestors(deepest).count(), DEPTH);
    trie.clear();
    assert_eq!(snapshot.len(), DEPTH);
  }};
}

#[test]
fn local_tries_can_be_deep() {
  type Trie = unsync::Radix<u8, usize>;
  on_a_small_stack(|| {
    check!(Trie::new(), |trie: &mut Trie| trie.clone(), Trie::clone);
  });
}

#[test]
fn shared_tries_can_be_deep() {
  type Trie = sync::Radix<u8, usize>;
  type Txn = sync::Txn<u8, usize>;
  on_a_small_stack(|| {
    let freeze = |txn: &mut Txn| {
      let trie = core::mem::replace(txn, Trie::new().txn()).commit();
      *txn = trie.txn();
      trie
    };
    check!(Trie::new().txn(), freeze, Trie::txn);
  });
}

/// The longest key comes first, and each one after it splits the edge at the top.
#[test]
fn a_hundred_thousand_keys_can_be_nested() {
  on_a_small_stack(|| {
    let depth = if cfg!(miri) { 60 } else { 100_000 };
    let key = vec![b'a'; depth];
    let mut trie = unsync::Radix::<u8, usize>::new();
    for len in (1..=depth).rev() {
      assert_eq!(trie.insert(&key[..len], len), None);
    }
    assert_eq!((trie.len(), trie.get(&key)), (depth, Some(&depth)));
    let snapshot = trie.clone();
    assert_eq!(trie.remove(&key), Some(depth));
    assert_eq!(trie.get_ancestor(&key), Some(&(depth - 1)));
    assert_eq!(trie.delete_prefix(&key[..1]), depth - 1);
    drop(trie);
    assert_eq!(snapshot.get_ancestor(&key), Some(&depth));
  });
}
