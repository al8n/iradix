use core::{
  cell::Cell,
  marker::PhantomData,
  ops::Bound::{self, Excluded, Included, Unbounded},
};
use std::{
  alloc::Global,
  collections::BTreeMap,
  panic::{AssertUnwindSafe, catch_unwind},
  rc::Rc,
  sync::{Arc, Barrier},
  thread,
};

use iradix::{BorrowedKey, Scratch, Utf8, sync, unsync};

#[derive(Clone, PartialEq, Eq, Debug)]
#[repr(align(64))]
struct AlignedVal(u64);

/// Verifies `sync::Radix` snapshot reads concurrently with in-place mutations on the same
/// shared nodes across the `strong_count` 2 -> 1 transition (wide tables, long labels,
/// plain, boxed, large, and UTF-8 values). Runs under ASan/LSan/MSan/TSan, Valgrind, and Miri.
#[test]
fn concurrent_tsan_snapshot_reads_and_in_place_mutations() {
  let rounds = if cfg!(miri) { 2 } else { 64 };

  for round in 0..rounds {
    // 1. Wide table (> 16 edges) + long labels (> 16 bytes) + boxed values.
    let mut base: sync::Radix<u8, Box<u64>> = sync::Radix::new();
    let long_a = b"a/long-label-crossing-sixteen-bytes-alpha";
    let long_b = b"a/long-label-crossing-sixteen-bytes-omega";
    base.insert(b"a".as_slice(), Box::new(1));
    base.insert(long_a.as_slice(), Box::new(2));
    base.insert(long_b.as_slice(), Box::new(3));
    for i in 0u8..20 {
      base.insert(&[b'a', b'/', i], Box::new(100 + u64::from(i)));
    }
    base.insert(b"z".as_slice(), Box::new(999));

    let mut work = base.clone();
    // Copy root so root is unique to `work` while the `"a"` subtree has strong_count == 2.
    work.insert(b"z".as_slice(), Box::new(1000));

    let want_a: Vec<(Vec<u8>, u64)> = base
      .walk_prefix(b"a".as_slice())
      .map(|(k, v)| (k, **v))
      .collect();
    let barrier = Arc::new(Barrier::new(2));

    let done_work = thread::scope(|scope| {
      let b1 = Arc::clone(&barrier);
      let reader = scope.spawn(move || {
        b1.wait();
        assert_eq!(base.get(b"a".as_slice()), Some(&Box::new(1)));
        assert_eq!(base.get(long_a.as_slice()), Some(&Box::new(2)));
        assert_eq!(base.get(long_b.as_slice()), Some(&Box::new(3)));
        assert_eq!(base.get(b"z".as_slice()), Some(&Box::new(999)));
        let got: Vec<(Vec<u8>, u64)> = base
          .walk_prefix(b"a".as_slice())
          .map(|(k, v)| (k, **v))
          .collect();
        assert_eq!(got, want_a);
        drop(base);
      });

      let b2 = Arc::clone(&barrier);
      let writer = scope.spawn(move || {
        b2.wait();
        match round % 4 {
          0 => {
            assert_eq!(
              work.insert(long_a.as_slice(), Box::new(22)),
              Some(Box::new(2))
            );
            assert_eq!(work.remove(long_b.as_slice()), Some(Box::new(3)));
            // Shrink across table -> list boundary (20 -> 15).
            for i in 15u8..20 {
              assert!(work.delete_exact(&[b'a', b'/', i]));
            }
          }
          1 => {
            work.upsert_with(b"a".as_slice(), |old| old.map(|v| Box::new(*v + 50)));
            for i in 20u8..24 {
              assert_eq!(
                work.insert(&[b'a', b'/', i], Box::new(200 + u64::from(i))),
                None
              );
            }
          }
          2 => {
            assert_eq!(work.remove_descendants(b"a".as_slice()), 22);
            assert_eq!(work.insert(b"a/new".as_slice(), Box::new(77)), None);
          }
          _ => {
            assert_eq!(work.delete_prefix(b"a".as_slice()), 23);
          }
        }
        work
      });

      reader.join().unwrap();
      writer.join().unwrap()
    });
    assert_eq!(done_work.get(b"z".as_slice()), Some(&Box::new(1000)));
  }

  // 2. Plain values, large (`[u64; 5]`) values, and `Utf8` wide tables across concurrent threads.
  let mut plain: sync::Radix<u8, u64> = sync::Radix::new();
  let mut large: sync::Radix<u8, [u64; 5]> = sync::Radix::new();
  let mut text: sync::Radix<Utf8, String> = sync::Radix::new();
  for i in 0u8..20 {
    plain.insert(&[b'p', i], u64::from(i));
    large.insert(&[b'l', i], [u64::from(i); 5]);
    let ch = char::from(b'a' + i);
    text.insert(
      &format!("{ch}é/long-utf8-key-past-sixteen"),
      format!("v{i}"),
    );
  }
  let (mut plain_w, mut large_w, mut text_w) = (plain.clone(), large.clone(), text.clone());
  let barrier = Arc::new(Barrier::new(2));
  thread::scope(|scope| {
    let b1 = Arc::clone(&barrier);
    let r = scope.spawn(move || {
      b1.wait();
      assert_eq!(plain.len(), 20);
      assert_eq!(large.get(b"l\x05".as_slice()), Some(&[5; 5]));
      assert_eq!(
        text
          .get("aé/long-utf8-key-past-sixteen")
          .map(String::as_str),
        Some("v0")
      );
      drop((plain, large, text));
    });
    let b2 = Arc::clone(&barrier);
    let w = scope.spawn(move || {
      b2.wait();
      assert_eq!(plain_w.insert(b"p\x05".as_slice(), 555), Some(5));
      assert_eq!(large_w.remove(b"l\x05".as_slice()), Some([5; 5]));
      assert_eq!(
        text_w.insert("aé/long-utf8-key-past-sixteen", String::from("updated")),
        Some(String::from("v0"))
      );
      (plain_w, large_w, text_w)
    });
    r.join().unwrap();
    let (pw, lw, tw) = w.join().unwrap();
    assert_eq!(pw.get(b"p\x05".as_slice()), Some(&555));
    assert_eq!(lw.get(b"l\x05".as_slice()), None);
    assert_eq!(
      tw.get("aé/long-utf8-key-past-sixteen").map(String::as_str),
      Some("updated")
    );
  });
}

/// Exercises `IterWalk::is_before` on mid-edge (`Off::Split`) `<` and `>` bounds across all 9
/// `(Bound, Bound)` combinations for `BorrowedKey`, `u64`, `i64`, and `Path`, comparing
/// `range`, `range().rev()`, `values_range`, `values_range().rev()`, `seek_lower_bound`, and
/// `scan` against `BTreeMap`.
#[test]
fn iter_walk_mid_edge_range_and_scan_bounds() {
  fn all_bounds<K: Copy>(key: K) -> [Bound<K>; 3] {
    [Unbounded, Included(key), Excluded(key)]
  }

  // 1. `BorrowedKey<&str, String>` with multi-component compressed edges.
  let mut u_seg: unsync::Radix<String, u32> = unsync::Radix::new();
  let mut s_txn = sync::Radix::<String, u32>::new().txn();
  let mut seg_model: BTreeMap<Vec<String>, u32> = BTreeMap::new();
  let seg_entries: &[(&[&str], u32)] = &[
    (&["a", "m", "x"], 1),
    (&["a", "m", "y", "deep"], 2),
    (&["k", "p", "q"], 3),
    (&["z", "m", "x"], 4),
  ];
  for &(parts, val) in seg_entries {
    let bk = BorrowedKey::new(parts);
    u_seg.insert(bk, val);
    s_txn.insert(bk, val);
    seg_model.insert(parts.iter().map(|&s| String::from(s)).collect(), val);
  }
  let s_seg = s_txn.commit();

  // Probes that diverge mid-edge both BEFORE and AFTER stored edge components.
  let seg_probes: &[&[&str]] = if cfg!(miri) {
    &[&["a", "a"], &["a", "z"], &["a", "m", "a"], &["z", "z"]]
  } else {
    &[
      &["a", "a"],      // split at idx 1: "a" < "m"
      &["a", "z"],      // split at idx 1: "z" > "m"
      &["a", "m", "a"], // split at idx 2: "a" < "x"
      &["a", "m", "x"], // exact match
      &["a", "m", "y", "a"],
      &["a", "m", "y", "z"],
      &["k", "a"],
      &["k", "z"],
      &["z", "a"],
      &["z", "z"],
    ]
  };
  let mut scratch = Scratch::new();
  for &lo_s in seg_probes {
    for &hi_s in seg_probes {
      let lo_v: Vec<String> = lo_s.iter().map(|&s| String::from(s)).collect();
      let hi_v: Vec<String> = hi_s.iter().map(|&s| String::from(s)).collect();
      let lo_bk = BorrowedKey::new(lo_s);
      let hi_bk = BorrowedKey::new(hi_s);
      for lo_b in all_bounds(lo_bk) {
        for hi_b in all_bounds(hi_bk) {
          let m_lo = match lo_b {
            Unbounded => Unbounded,
            Included(_) => Included(lo_v.as_slice()),
            Excluded(_) => Excluded(lo_v.as_slice()),
          };
          let m_hi = match hi_b {
            Unbounded => Unbounded,
            Included(_) => Included(hi_v.as_slice()),
            Excluded(_) => Excluded(hi_v.as_slice()),
          };
          let inverted = match (lo_b, hi_b) {
            (Included(_), Included(_)) => lo_v > hi_v,
            (Included(_) | Excluded(_), Included(_) | Excluded(_)) => lo_v >= hi_v,
            _ => false,
          };
          let want: Vec<(Vec<String>, u32)> = if inverted {
            Vec::new()
          } else {
            seg_model
              .range::<[String], _>((m_lo, m_hi))
              .map(|(k, &v)| (k.clone(), v))
              .collect()
          };
          let mut want_rev = want.clone();
          want_rev.reverse();
          let want_vals: Vec<u32> = want.iter().map(|(_, v)| *v).collect();
          let want_vals_rev: Vec<u32> = want_rev.iter().map(|(_, v)| *v).collect();

          let got_u: Vec<_> = u_seg
            .range::<BorrowedKey<_, _>, _>((lo_b, hi_b))
            .map(|(k, &v)| (k, v))
            .collect();
          let got_u_rev: Vec<_> = u_seg
            .range::<BorrowedKey<_, _>, _>((lo_b, hi_b))
            .rev()
            .map(|(k, &v)| (k, v))
            .collect();
          let got_s_vals: Vec<_> = s_seg
            .values_range::<BorrowedKey<_, _>, _>((lo_b, hi_b))
            .copied()
            .collect();
          let got_s_vals_rev: Vec<_> = s_seg
            .values_range::<BorrowedKey<_, _>, _>((lo_b, hi_b))
            .rev()
            .copied()
            .collect();
          assert_eq!(got_u, want);
          assert_eq!(got_u_rev, want_rev);
          assert_eq!(got_s_vals, want_vals);
          assert_eq!(got_s_vals_rev, want_vals_rev);

          let mut scan = s_seg
            .scan::<BorrowedKey<_, _>, _, _>((lo_b, hi_b), &mut scratch)
            .unwrap();
          let mut scanned = Vec::new();
          while let Some((k, &v)) = scan.try_next().unwrap() {
            scanned.push((k.to_vec(), v));
          }
          assert_eq!(scanned, want);
        }
      }
    }
    let lo_v: Vec<String> = lo_s.iter().map(|&s| String::from(s)).collect();
    let want_seek: Vec<(Vec<String>, u32)> = seg_model
      .range::<[String], _>((Included(lo_v.as_slice()), Unbounded))
      .map(|(k, &v)| (k.clone(), v))
      .collect();
    let got_seek: Vec<_> = u_seg
      .seek_lower_bound(BorrowedKey::new(lo_s))
      .map(|(k, &v)| (k, v))
      .collect();
    assert_eq!(got_seek, want_seek);
  }

  // 2. `u64` and `i64` keys (IterWalk over 8-byte big-endian encodings with compressed edges).
  let mut u64_trie: unsync::Radix<u8, u32> = unsync::Radix::new();
  let mut u64_model: BTreeMap<u64, u32> = BTreeMap::new();
  for (i, &k) in [
    0x0102_0500_0000_0000u64,
    0x0102_0500_1000_0000u64,
    0x0102_0500_1000_00ffu64,
    0x7f00_0000_0000_0000u64,
    0xff00_0000_0000_0000u64,
  ]
  .iter()
  .enumerate()
  {
    u64_trie.insert(&k, i as u32);
    u64_model.insert(k, i as u32);
  }
  let u64_probes: &[u64] = if cfg!(miri) {
    &[
      0x0102_0400_0000_0000u64,
      0x0102_0500_0800_0000u64,
      0x0102_0600_0000_0000u64,
    ]
  } else {
    &[
      0x0102_0400_0000_0000u64, // mid-edge < at byte 2
      0x0102_0500_0000_0000u64, // exact
      0x0102_0500_0800_0000u64, // mid-edge < at byte 4
      0x0102_0500_1000_0080u64, // mid-edge < at byte 7
      0x0102_0600_0000_0000u64, // mid-edge > at byte 2
      0x7f00_0000_0000_0001u64, // mid-edge > at byte 7
    ]
  };
  let mut u8_scratch = Scratch::new();
  for &lo in u64_probes {
    for &hi in u64_probes {
      for lo_b in all_bounds(lo) {
        for hi_b in all_bounds(hi) {
          let inverted = match (lo_b, hi_b) {
            (Included(_), Included(_)) => lo > hi,
            (Included(_) | Excluded(_), Included(_) | Excluded(_)) => lo >= hi,
            _ => false,
          };
          let want: Vec<u32> = if inverted {
            Vec::new()
          } else {
            u64_model.range((lo_b, hi_b)).map(|(_, &v)| v).collect()
          };
          let got: Vec<u32> = u64_trie.values_range((lo_b, hi_b)).copied().collect();
          assert_eq!(got, want);
          let mut scan = u64_trie.scan((lo_b, hi_b), &mut u8_scratch).unwrap();
          let mut scanned_rev = Vec::new();
          while let Some((_, &v)) = scan.try_next_back().unwrap() {
            scanned_rev.push(v);
          }
          scanned_rev.reverse();
          assert_eq!(scanned_rev, want);
        }
      }
    }
  }

  let mut i64_txn = sync::Radix::<u8, u32>::new().txn();
  let mut i64_model: BTreeMap<i64, u32> = BTreeMap::new();
  for (i, &k) in [i64::MIN, -1000, -500, -1, 0, 1, 500, 1000, i64::MAX]
    .iter()
    .enumerate()
  {
    i64_txn.insert(&k, i as u32);
    i64_model.insert(k, i as u32);
  }
  for &lo in &[-2000i64, -750, -250, 0, 250, 750, 2000] {
    for &hi in &[-750i64, -1, 0, 750, 2000] {
      let want: Vec<u32> = if lo <= hi {
        i64_model.range(lo..=hi).map(|(_, &v)| v).collect()
      } else {
        Vec::new()
      };
      let got: Vec<u32> = i64_txn.values_range(lo..=hi).copied().collect();
      assert_eq!(got, want);
      let mut got_rev: Vec<u32> = i64_txn.range(lo..=hi).rev().map(|(_, &v)| v).collect();
      got_rev.reverse();
      assert_eq!(got_rev, want);
    }
  }

  // 3. `std::path::Path` mid-edge bounds when `std` feature is enabled.
  #[cfg(feature = "std")]
  {
    use std::{ffi::OsString, path::Path};

    let to_parts = |p: &Path| -> Vec<OsString> {
      p.components()
        .map(|c| c.as_os_str().to_os_string())
        .collect()
    };
    let mut p_trie: unsync::Radix<OsString, u32> = unsync::Radix::new();
    let mut p_model: BTreeMap<Vec<OsString>, u32> = BTreeMap::new();
    for (i, raw) in ["a/m/x", "a/m/y/z", "k/p/q", "z/m/x"].iter().enumerate() {
      let p = Path::new(raw);
      p_trie.insert(p, i as u32);
      p_model.insert(to_parts(p), i as u32);
    }
    let p_probes = ["a/a", "a/z", "a/m/a", "a/m/x", "a/m/z", "k/a", "z/z"];
    for &lo_s in &p_probes {
      for &hi_s in &p_probes {
        let lo_p = Path::new(lo_s);
        let hi_p = Path::new(hi_s);
        let lo_v = to_parts(lo_p);
        let hi_v = to_parts(hi_p);
        let want: Vec<u32> = if lo_v <= hi_v {
          p_model
            .range::<[OsString], _>((Included(lo_v.as_slice()), Included(hi_v.as_slice())))
            .map(|(_, &v)| v)
            .collect()
        } else {
          Vec::new()
        };
        let got: Vec<u32> = p_trie.values_range(lo_p..=hi_p).copied().collect();
        assert_eq!(got, want);
        let mut got_rev: Vec<u32> = p_trie.range(lo_p..=hi_p).rev().map(|(_, &v)| v).collect();
        got_rev.reverse();
        assert_eq!(got_rev, want);
      }
    }
  }
}

/// Covers `ValuesRange`, interleaved `next_ref`/`next_back_ref` on `Iter` and `Range`,
/// `nth`/`nth_back` and partial `count()` on all 6 cursor iterators, `ExactSizeIterator::len()`,
/// and `first_value`/`last_value` across empty, root-only, single-edge, wide, and deep tries.
#[test]
fn values_range_lending_nth_and_count_contracts() {
  // `first_value` / `last_value` across shapes.
  let mut empty_u: unsync::Radix<u8, u32> = unsync::Radix::new();
  let empty_s: sync::Radix<u8, u32> = sync::Radix::new();
  assert_eq!((empty_u.first_value(), empty_u.last_value()), (None, None));
  assert_eq!((empty_s.first_value(), empty_s.last_value()), (None, None));
  assert_eq!(empty_u.values_range::<[u8], _>(..).next(), None);
  assert_eq!(empty_s.values_range::<[u8], _>(..).next_back(), None);

  empty_u.insert(b"".as_slice(), 10);
  assert_eq!(
    (empty_u.first_value(), empty_u.last_value()),
    (Some(&10), Some(&10))
  );
  assert!(empty_u.values_range::<[u8], _>(..).copied().eq([10]));

  empty_u.insert(b"only".as_slice(), 20);
  assert_eq!(
    (empty_u.first_value(), empty_u.last_value()),
    (Some(&10), Some(&20))
  );
  empty_u.remove(b"".as_slice());
  assert_eq!(
    (empty_u.first_value(), empty_u.last_value()),
    (Some(&20), Some(&20))
  );

  // Multi-level trie with root value, wide root (> 16 edges), and deep chain.
  let mut u_trie: unsync::Radix<u8, u32> = unsync::Radix::new();
  let mut s_txn = sync::Radix::<u8, u32>::new().txn();
  let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
  let mut add = |k: &[u8], v: u32| {
    u_trie.insert(k, v);
    s_txn.insert(k, v);
    model.insert(k.to_vec(), v);
  };
  add(b"", 0);
  for i in 0u8..20 {
    add(&[b'a' + i], 10 + u32::from(i));
  }
  add(b"c/1", 101);
  add(b"c/2", 102);
  add(b"c/2/deep/leaf", 103);
  add(b"c/3", 104);
  let s_trie = s_txn.commit();
  let s_open = s_trie.txn();

  let all_vals: Vec<u32> = model.values().copied().collect();
  let all_entries: Vec<(Vec<u8>, u32)> = model.iter().map(|(k, &v)| (k.clone(), v)).collect();
  assert_eq!(u_trie.first_value(), all_vals.first());
  assert_eq!(u_trie.last_value(), all_vals.last());
  assert_eq!(s_trie.first_value(), all_vals.first());
  assert_eq!(s_trie.last_value(), all_vals.last());
  assert_eq!(s_open.first_value(), all_vals.first());
  assert_eq!(s_open.last_value(), all_vals.last());

  // `ValuesRange`: forward, reverse, interleaved, inverted, equal-excluded, fold/rfold/last/Debug/clone/Fused.
  let mut vr = u_trie.values_range(b"b".as_slice()..=b"e".as_slice());
  let vr_clone = vr.clone();
  let vr_dbg = format!("{vr:?}");
  assert!(vr_dbg.starts_with("ValuesRange("));
  let want_be: Vec<u32> = model
    .range::<[u8], _>((Included(b"b".as_slice()), Included(b"e".as_slice())))
    .map(|(_, &v)| v)
    .collect();
  assert_eq!(vr_clone.clone().copied().collect::<Vec<_>>(), want_be);
  assert_eq!(
    vr_clone.clone().fold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    want_be
  );
  let mut want_be_rev = want_be.clone();
  want_be_rev.reverse();
  assert_eq!(
    vr_clone.clone().rfold(Vec::new(), |mut a, &v| {
      a.push(v);
      a
    }),
    want_be_rev
  );
  assert_eq!(vr_clone.last().copied(), want_be.last().copied());

  let mut front = Vec::new();
  let mut back = Vec::new();
  let mut toggle = true;
  loop {
    let next = if toggle { vr.next() } else { vr.next_back() };
    let Some(&v) = next else { break };
    if toggle {
      front.push(v);
    } else {
      back.push(v);
    }
    toggle = !toggle;
  }
  assert_eq!(vr.next(), None);
  assert_eq!(vr.next_back(), None);
  back.reverse();
  front.extend(back);
  assert_eq!(front, want_be);

  // Inverted & equal-excluded `ValuesRange` on `sync::Radix` and `sync::Txn`.
  assert_eq!(
    s_trie
      .values_range(b"z".as_slice()..=b"a".as_slice())
      .next(),
    None
  );
  assert_eq!(
    s_open
      .values_range::<[u8], _>((Excluded(b"c".as_slice()), Excluded(b"c".as_slice())))
      .next(),
    None
  );
  assert_eq!(
    s_open
      .values_range::<[u8], _>((Included(b"c".as_slice()), Excluded(b"c".as_slice())))
      .next(),
    None
  );

  // Interleaved `next_ref` / `next_back_ref` on `Iter` and `Range` for both `unsync` and `sync`.
  let mut s_iter = s_trie.iter();
  let mut f_entries = Vec::new();
  let mut b_entries = Vec::new();
  let mut left_len = all_entries.len();
  let mut take_front = true;
  loop {
    assert_eq!(s_iter.len(), left_len);
    let item = if take_front {
      s_iter.next_ref()
    } else {
      s_iter.next_back_ref()
    };
    let Some((k, &v)) = item else { break };
    if take_front {
      f_entries.push((k.to_vec(), v));
    } else {
      b_entries.push((k.to_vec(), v));
    }
    left_len -= 1;
    take_front = !take_front;
  }
  assert_eq!(s_iter.len(), 0);
  assert_eq!(s_iter.next_ref(), None);
  assert_eq!(s_iter.next_back_ref(), None);
  b_entries.reverse();
  f_entries.extend(b_entries);
  assert_eq!(f_entries, all_entries);

  // `Range::next_ref` / `next_back_ref` on `Utf8` (`&str` view) on `sync::Radix`.
  let mut text_txn = sync::Radix::<Utf8, u32>::new().txn();
  for (i, &k) in ["alpha", "beta", "gamma", "delta", "epsilon"]
    .iter()
    .enumerate()
  {
    text_txn.insert(k, i as u32);
  }
  let text_trie = text_txn.commit();
  let mut tr = text_trie.range("beta"..="gamma");
  assert_eq!(tr.next_ref(), Some(("beta", &1)));
  assert_eq!(tr.next_back_ref(), Some(("gamma", &2)));
  assert_eq!(tr.next_ref(), Some(("delta", &3)));
  assert_eq!(tr.next_back_ref(), Some(("epsilon", &4)));
  assert_eq!(tr.next_ref(), None);
  assert_eq!(tr.next_back_ref(), None);

  // `nth`, `nth_back`, past-end, `usize::MAX`, and partial `count()` across all 6 cursor iterators.
  let zero = 0usize;
  let mut it = u_trie.iter();
  assert_eq!(it.nth(zero).map(|(_, &v)| v), Some(all_vals[0]));
  assert_eq!(it.nth(2).map(|(_, &v)| v), Some(all_vals[3]));
  assert_eq!(
    it.nth_back(zero).map(|(_, &v)| v),
    Some(all_vals[all_vals.len() - 1])
  );
  assert_eq!(
    it.nth_back(2).map(|(_, &v)| v),
    Some(all_vals[all_vals.len() - 4])
  );
  assert_eq!(it.len(), all_vals.len() - 8);
  assert_eq!(it.clone().count(), all_vals.len() - 8);
  assert_eq!(it.nth(usize::MAX), None);
  assert_eq!(it.len(), 0);
  assert_eq!(it.nth_back(usize::MAX), None);

  let mut keys = s_trie.keys();
  assert_eq!(keys.nth(zero), Some(all_entries[0].0.clone()));
  assert_eq!(
    keys.nth_back(1),
    Some(all_entries[all_entries.len() - 2].0.clone())
  );
  assert_eq!(keys.len(), all_entries.len() - 3);
  assert_eq!(keys.count(), all_entries.len() - 3);

  let mut vals = s_trie.values();
  assert_eq!(vals.nth(3).copied(), Some(all_vals[3]));
  assert_eq!(
    vals.nth_back(3).copied(),
    Some(all_vals[all_vals.len() - 4])
  );
  assert_eq!(vals.len(), all_vals.len() - 8);
  assert_eq!(vals.count(), all_vals.len() - 8);

  let mut rng = u_trie.range(b"b".as_slice()..=b"e".as_slice());
  assert_eq!(rng.nth(1).map(|(_, &v)| v), Some(want_be[1]));
  assert_eq!(
    rng.nth_back(1).map(|(_, &v)| v),
    Some(want_be[want_be.len() - 2])
  );
  assert_eq!(rng.clone().count(), want_be.len() - 4);
  assert_eq!(rng.nth(usize::MAX), None);

  let mut vr2 = s_trie.values_range(b"b".as_slice()..=b"e".as_slice());
  assert_eq!(vr2.nth(zero).copied(), Some(want_be[0]));
  assert_eq!(
    vr2.nth_back(zero).copied(),
    Some(want_be[want_be.len() - 1])
  );
  assert_eq!(vr2.clone().count(), want_be.len() - 2);
  assert_eq!(vr2.nth_back(usize::MAX), None);

  let mut desc = u_trie.descendants(b"c".as_slice());
  assert_eq!(desc.nth(zero).copied(), Some(101));
  assert_eq!(desc.nth_back(zero).copied(), Some(104));
  assert_eq!(desc.clone().count(), 2);
  assert_eq!(desc.nth(10), None);
}

/// Covers wide byte tables (`> 16` edges, `16 <-> 17` transitions, `clear_edges` + re-insert),
/// large (`[u64; 5]`) and over-aligned (`align(64)`) values, `ptr_eq`/`shares_prefix`/
/// `for_each_changed` fallback, `FromIterator` on `unsync` & `Utf8`, and positive/negative
/// `Send`/`Sync` bounds under sanitizers, Valgrind, and Miri.
#[test]
fn wide_table_large_values_and_versions_under_sanitizers() {
  // 1. Wide byte table: grow 0 -> 24, snapshot, shrink across 17 -> 16, clear_edges, re-insert.
  let mut wide_u: unsync::Radix<u8, Box<u64>> = unsync::Radix::new();
  wide_u.insert(b"".as_slice(), Box::new(999));
  for i in 0u8..24 {
    wide_u.insert(&[i], Box::new(u64::from(i)));
  }
  let snap_u = wide_u.clone();
  for i in 16u8..24 {
    assert_eq!(wide_u.remove(&[i]), Some(Box::new(u64::from(i))));
  }
  assert_eq!(wide_u.len(), 17);
  // Re-grow back past 16, then `remove_descendants(b"")` (`clear_edges`), then re-insert.
  for i in 16u8..22 {
    assert_eq!(wide_u.insert(&[i], Box::new(100 + u64::from(i))), None);
  }
  assert_eq!(wide_u.remove_descendants(b"".as_slice()), 22);
  assert_eq!(wide_u.len(), 1);
  assert_eq!(wide_u.get(b"".as_slice()), Some(&Box::new(999)));
  for i in 0u8..20 {
    assert_eq!(wide_u.insert(&[i], Box::new(200 + u64::from(i))), None);
  }
  assert_eq!(wide_u.len(), 21);
  assert_eq!(snap_u.len(), 25);
  for i in 0u8..24 {
    assert_eq!(snap_u.get(&[i]), Some(&Box::new(u64::from(i))));
  }

  // 2. Large (`[u64; 5]`) and over-aligned (`AlignedVal`) values through full `unsync` + `sync` API.
  let mut large_u: unsync::Radix<u8, [u64; 5]> = unsync::Radix::new();
  let mut aligned_txn = sync::Radix::<u8, AlignedVal>::new().txn();
  large_u.insert(b"".as_slice(), [99; 5]);
  aligned_txn.insert(b"".as_slice(), AlignedVal(99));
  for i in 0u8..22 {
    large_u.insert(&[i, i.wrapping_add(1)], [u64::from(i); 5]);
    aligned_txn.insert(&[i, i.wrapping_add(1)], AlignedVal(u64::from(i)));
  }
  let large_snap = large_u.clone();
  let aligned_snap = aligned_txn.commit();
  let mut aligned_w = aligned_snap.txn();
  assert_eq!(large_u.remove(b"\x05\x06".as_slice()), Some([5; 5]));
  assert_eq!(
    aligned_w.remove(b"\x05\x06".as_slice()),
    Some(AlignedVal(5))
  );
  assert_eq!(large_u.delete_prefix(b"\x0a".as_slice()), 1);
  let drained = aligned_w.drain_prefix(b"\x0a".as_slice());
  assert_eq!(drained, [AlignedVal(10)]);
  let aligned_next = aligned_w.commit();
  assert_eq!(large_snap.get(b"\x05\x06".as_slice()), Some(&[5; 5]));
  assert_eq!(
    aligned_snap.get(b"\x05\x06".as_slice()),
    Some(&AlignedVal(5))
  );
  assert_eq!(aligned_next.get(b"\x05\x06".as_slice()), None);

  // 3. `ptr_eq`, `shares_prefix`, and `for_each_changed` fallback (`old.len() + new.len() >= 16 * marks.len()`).
  let mut v_old: sync::Radix<u8, u64> = sync::Radix::new();
  for i in 0u8..20 {
    v_old.insert(&[i], u64::from(i));
  }
  let mut v_txn = v_old.txn();
  assert!(v_txn.ptr_eq(&v_old));
  v_txn.insert(&[5u8], 500);
  assert!(!v_txn.ptr_eq(&v_old));
  assert!(!v_txn.shares_prefix(&v_old, &[5u8]));
  assert!(v_txn.shares_prefix(&v_old, &[6u8]));
  let mut marks: sync::Radix<u8, u8> = sync::Radix::new();
  marks.insert(&[5u8], 5);
  marks.insert(&[6u8], 6);
  let mut hit = Vec::new();
  v_txn.for_each_changed(&v_old, &marks, |&m| hit.push(m));
  assert_eq!(hit, [5]);

  // 4. `FromIterator` on `unsync::Radix<u8, _>` and `unsync::Radix<Utf8, _>` (including invalid UTF-8).
  let from_bytes: unsync::Radix<u8, u32> = [(b"a".to_vec(), 1), (b"ab".to_vec(), 2)]
    .into_iter()
    .collect();
  assert_eq!(from_bytes.len(), 2);
  assert_eq!(from_bytes.get(b"ab".as_slice()), Some(&2));

  let from_utf8: unsync::Radix<Utf8, u32> = [
    (Utf8::slice("héllo").to_vec(), 1),
    (Utf8::slice("world").to_vec(), 2),
  ]
  .into_iter()
  .collect();
  assert_eq!(from_utf8.get("héllo"), Some(&1));

  let bad_utf8 = catch_unwind(AssertUnwindSafe(|| {
    let _: unsync::Radix<Utf8, u32> = [(vec![Utf8::new(0xFF)], 1)].into_iter().collect();
  }));
  assert!(bad_utf8.is_err());

  // 5. Compile-time positive and negative `Send` / `Sync` checks.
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
    assert!(!Traits::<unsync::Radix<u8, u64>>::SEND);
    assert!(!Traits::<unsync::Radix<u8, u64>>::SYNC);
    assert!(!Traits::<unsync::Iter<'_, u8, u64>>::SEND);
    assert!(!Traits::<unsync::Iter<'_, u8, u64>>::SYNC);
    assert!(!Traits::<unsync::Scan<'_, '_, u8, u64>>::SEND);
    assert!(!Traits::<unsync::Scan<'_, '_, u8, u64>>::SYNC);

    assert!(Traits::<sync::Radix<u8, u64>>::SEND);
    assert!(Traits::<sync::Radix<u8, u64>>::SYNC);
    assert!(Traits::<sync::Txn<u8, u64>>::SEND);
    assert!(Traits::<sync::Txn<u8, u64>>::SYNC);
    assert!(Traits::<sync::Iter<'_, u8, u64>>::SEND);
    assert!(Traits::<sync::Iter<'_, u8, u64>>::SYNC);
    assert!(Traits::<sync::Range<'_, u8, u64>>::SEND);
    assert!(Traits::<sync::Range<'_, u8, u64>>::SYNC);
    assert!(Traits::<sync::ValuesRange<'_, u8, u64>>::SEND);
    assert!(Traits::<sync::ValuesRange<'_, u8, u64>>::SYNC);
    assert!(Traits::<sync::Descendants<'_, u8, u64>>::SEND);
    assert!(Traits::<sync::Descendants<'_, u8, u64>>::SYNC);
    assert!(Traits::<sync::Scan<'_, '_, u8, u64>>::SEND);
    assert!(Traits::<sync::Scan<'_, '_, u8, u64>>::SYNC);
    assert!(Traits::<Scratch<u8>>::SEND);
    assert!(Traits::<Scratch<u8>>::SYNC);

    // Non-Send or non-Sync `V`, `C`, or `A` must block `Send` and `Sync` on `sync::*`.
    assert!(!Traits::<sync::Radix<u8, Rc<u8>>>::SEND);
    assert!(!Traits::<sync::Radix<u8, Rc<u8>>>::SYNC);
    assert!(!Traits::<sync::Txn<u8, Rc<u8>>>::SEND);
    assert!(!Traits::<sync::Txn<u8, Rc<u8>>>::SYNC);
    assert!(!Traits::<sync::Radix<u8, Cell<u8>>>::SEND);
    assert!(!Traits::<sync::Radix<u8, Cell<u8>>>::SYNC);
    assert!(!Traits::<sync::Radix<u8, u64, Rc<Global>>>::SEND);
    assert!(!Traits::<sync::Radix<u8, u64, Rc<Global>>>::SYNC);
    assert!(!Traits::<Scratch<Rc<u8>>>::SEND);
    assert!(!Traits::<Scratch<Rc<u8>>>::SYNC);
  };
}
