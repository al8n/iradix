# Migrating from `iradix` 0.5 to 0.6

`iradix` 0.6 is a major internal and API cleanup over 0.5 (requires **Rust 1.100**, zero
external dependencies in every build). This guide walks through every breaking change and
its replacement.

## Summary checklist

1. Replace `Radix<char, V>` with `Radix<Utf8, V>` for `str` / `String` keys.
2. Replace `*_rev()` methods and `Rev*` iterator types with `.rev()`; update code that
   names the return type of `iter()` from `Range` to `Iter`.
3. Update custom allocator usage to `SharedAllocator` (`&alloc`, `Rc<A>`, `Arc<A>`,
   `Global`, or `System`), remove the `A` type parameter from `Ancestors` / `PathEntries`,
   and expect `Vec<C>` / `String` (not `Vec<C, A>`) from read iterators and `minimum` /
   `maximum`.
4. Replace the removed `watch` / `future` / `tokio` / `smol` features with `ptr_eq`,
   `shares_prefix`, and `for_each_changed`.
5. Rename `RadixKey::Owned` / `to_owned` to `RadixKey::Stored` / `to_stored`, update any
   generic code assuming `C: Ord` or `C: Ord + Clone` to `Component` (note `Component`
   requires `Clone` for non-`Utf8` types, affecting read methods, `PathEntries`,
   `Values`, and `Descendants`), replace `Ancestors::as_slice` / `PathEntries::as_slice`
   with `.collect()`, and drop `const` / inherent-UFCS expectations on
   `sync::Txn` methods other than `commit`.

---

## 1. String tries: `Radix<char, V>` → `Radix<Utf8, V>`

In 0.5, `str` and `String` keys decomposed into `char`s (`Radix<char, V>`), so ordered
queries returned `Vec<char>`.

In 0.6, `str`, `String`, and their wrappers (`Box<str>`, `Arc<str>`, `Rc<str>`,
`Cow<'_, str>`) store [`Utf8`] bytes (`Radix<Utf8, V>`). UTF-8 byte order matches `str`
lexicographical order, keys are stored with 4× less label overhead for ASCII text, and
every key-returning read gives back a `String` (or `&str` via `next_ref` / `scan`).

**Before (0.5):**

```rust
use iradix::unsync::Radix;

let mut trie: Radix<char, u32> = Radix::new();
trie.insert("alice", 1);
let (min_key, min_val): (Vec<char>, &u32) = trie.minimum().unwrap();
let entries: Vec<(Vec<char>, &u32)> = trie.iter().collect();
```

**After (0.6):**

```rust
use iradix::{Utf8, unsync::Radix};

let mut trie: Radix<Utf8, u32> = Radix::new();
trie.insert("alice", 1);
let (min_key, min_val): (String, &u32) = trie.minimum().unwrap();
let entries: Vec<(String, &u32)> = trie.iter().collect();
```

Notes:

- `[char]`, `Vec<char>`, and `[char; N]` keys still use `Radix<char, V>` and still yield
  `Vec<char>`.
- On `<str as RadixKey>` and `<String as RadixKey>`, the associated types changed from
  `Component<'a> = char`, `Iter<'a> = core::str::Chars<'a>`, `Owned = char` to
  `Component<'a> = &'a Utf8`, `Iter<'a> = core::slice::Iter<'a, Utf8>`, `Stored = Utf8`.
- `Utf8` intentionally does not implement `Ord` so string tries cannot be queried with raw
  `&[u8]`, integers, or `OsStr` keys.
- `FromIterator<(Vec<Utf8>, V)>` is supported on `Radix<Utf8, V>` and panics if any key is
  not valid UTF-8.

---

## 2. Double-ended iterators, removed `Rev*` types, and `Iter`

Every cursor iterator in 0.6 implements `DoubleEndedIterator` natively without cloning
bounds or building separate reverse types. `RevValues`, `RevDescendants`, and `RevRange`
and their `*_rev` / `seek_reverse_lower_bound` constructors have been removed.

| 0.5 | 0.6 |
|---|---|
| `trie.values_rev()` | `trie.values().rev()` |
| `trie.descendants_rev(key)` | `trie.descendants(key).rev()` |
| `trie.range_rev(bounds)` | `trie.range(bounds).rev()` |
| `trie.seek_reverse_lower_bound(key)` | `trie.range((Bound::Unbounded, Bound::Included(key))).rev()` |
| `trie.walk_prefix_rev(prefix)` | `trie.walk_prefix(prefix).rev()` |
| `trie.walk_prefix_strict_rev(prefix)` | `trie.walk_prefix_strict(prefix).rev()` |
| `trie.walk_path_rev(key)` | `trie.walk_path(key).rev()` |

### `iter()` now returns `Iter`, not `Range`

In 0.5, `Radix::iter()` and `<&Radix as IntoIterator>::IntoIter` returned `Range<'_, C, V,
A>`. In 0.6, they return a dedicated `Iter<'_, C, V, A>` that implements
`ExactSizeIterator`, `DoubleEndedIterator`, `FusedIterator`, and lending `next_ref()` /
`next_back_ref()`.

If your code named the return type of `iter()`, change `Range<'a, C, V, A>` to
`Iter<'a, C, V, A>`. `Ancestors::as_slice()` and `PathEntries::as_slice()` have also been
removed so ancestor iterators can be made lazy later; use `.collect::<Vec<_>>()` if you
need a slice.

### Changed iterator struct and trait bounds

- `Ancestors<'a, V, A>` and `PathEntries<'a, C, V, A>` dropped their `A` parameter, and
  `PathEntries<'a, C: Component, V>` now requires `C: Component` on the struct itself.
- `Values` and `Descendants` previously implemented `Iterator`, `DoubleEndedIterator`,
  `ExactSizeIterator` (`Values`), `FusedIterator`, and `Debug` with no bound on `C`, and
  `Clone` with `A: Allocator + Clone` and no bound on `C`. In 0.6, those iterator and
  `Debug` impls require `C: Component` (with `A: Allocator`), and `Clone` requires
  `C: Clone` (without `A: Clone`).
- `Keys`, `Range`, and `PathEntries` replaced `C: Ord + Clone` / `A: Allocator + Clone`
  with `C: Component` and `A: Allocator` (`Debug` now bounds on `C::Key: Debug`, and
  `Keys::Item` / `Range::Item` / `PathEntries::Item` yield `C::Key` instead of
  `Vec<C, A>`). `Keys` also gained `ExactSizeIterator`, and `Descendants` gained
  `DoubleEndedIterator`.

### Zero-copy lending and reusable `Scratch` scans (new in 0.6)

- Call `next_ref()` / `next_back_ref()` on `Iter` or `Range` to borrow `(&C::View, &V)`
  (`(&str, &V)` for `Utf8`, `(&[C], &V)` for other components) without allocating a key on
  each step.
- Call `values_range(bounds)`, `first_value()`, or `last_value()` when you do not need
  reconstructed keys.
- Use `Scratch::new()` (or `Scratch::new_in(alloc)`) with `scan` / `scan_prefix` to reuse
  cursor memory across queries and handle allocation errors explicitly via `try_next()` /
  `try_next_back()`.

---

## 3. Custom allocators: `SharedAllocator` and global-allocated reads

### `SharedAllocator` replaces `Allocator + Clone`

A persistent trie stores a clone of its allocator in nodes and snapshots and frees with one
clone what another clone allocated. `Allocator + Clone` does not guarantee that clones
refer to the same allocator (for example, cloning a bump arena may create a separate
arena).

In 0.6, `Radix::new_in`, cloning snapshots, `sync::Radix::txn`, and mutators require
`A: SharedAllocator` (`unsafe trait SharedAllocator: Allocator + Clone`). Built-in
implementations are provided for:

- `std::alloc::Global`
- `std::alloc::System` (when the `std` feature is enabled)
- `&'a A` for any `&'a A: Allocator` (covering both `A: Allocator + ?Sized` and arenas
  that implement `Allocator` only by reference, such as `bumpalo::Bump`)
- `Rc<A>` for any `A: Allocator + ?Sized`
- `Arc<A>` for any `A: Allocator + ?Sized` (when `target_has_atomic = "ptr"`)

**Before (0.5):**

```rust
let mut trie = Radix::new_in(my_arena);
```

**After (0.6):**

```rust
// Option A: borrow any allocator (works even if `MyArena` is `!Clone` or clones a fresh arena).
let mut trie = Radix::new_in(&my_arena);

// Option B: share ownership through `Rc` or `Arc`.
let arena = std::rc::Rc::new(my_arena);
let mut trie = Radix::new_in(arena);

// Option C: if your allocator's clones truly share one backing allocator and never unwind on clone:
// SAFETY: clones free/grow/shrink each other's blocks, memory stays valid while any clone lives,
// and `Clone::clone` does not unwind.
unsafe impl iradix::SharedAllocator for MySharedAlloc {}
```

### Reads no longer allocate from `A`

In 0.5, read iterators and `minimum` / `maximum` reconstructed keys as `Vec<C, A>` in the
trie's allocator `A` and required `A: Allocator + Clone`.

In 0.6:

- Read methods (`get`, `contains`, `get_ancestor`, `strict_ancestor`, `has_ancestor`,
  `iter`, `keys`, `values`, `range`, `seek_lower_bound`, `walk_prefix`,
  `walk_prefix_strict`, `walk_path`, `ancestors`, `descendants`,
  `descendants_inclusive`, `minimum`, `maximum`, `clear`, `Txn::commit`) require only
  `A: Allocator` (down from `A: Allocator + Clone` on iterators, `minimum`, `maximum`,
  and `watch`-feature `Txn::commit`).
- Key-bearing read methods (`get`, `contains`, `get_ancestor`, `strict_ancestor`,
  `has_ancestor`, `ancestors`, `descendants`, `descendants_inclusive`, `values`) changed
  their component bound from `C: Ord` to `C: Component`, so custom component types must
  implement `Clone` in addition to `Ord` even for read-only tries.
- A trie in a full arena can always be read without touching the arena.
- `minimum`, `maximum`, `iter`, `keys`, `range`, `seek_lower_bound`, `walk_prefix`,
  `walk_prefix_strict`, and `walk_path` return `C::Key` (`Vec<C>` in `Global`, or
  `String` for `Utf8`) instead of `Vec<C, A>`.
- `Ancestors<'a, V>` and `PathEntries<'a, C: Component, V>` no longer take an `A` type
  parameter.
- `drain_descendants`, `drain_prefix`, `try_drain_descendants`, and `try_drain_prefix`
  still return `Vec<V, A>` in the trie's allocator `A`.
- To allocate scan buffers from a custom allocator `B`, pass `&mut Scratch::new_in(b)` to
  `scan` or `scan_prefix`.

---

## 4. Watches removed: use `shares_prefix` and `for_each_changed`

The optional `watch`, `future`, `tokio`, and `smol` Cargo features (along with `Watch`,
`Watch::{block_wait, block_wait_timeout, changed, changed_timeout}`, `Changed`,
`ChangedTimeout`, `RuntimeLite`, `TokioRuntime`, `SmolRuntime`, and `sync::Radix`'s
`watch`, `watch_prefix`, `get_watch`, `notify_changes_since`, and `publish_to`) have been
removed. All builds of `iradix` 0.6 now have zero external dependencies, and
`sync::Radix::new` / `new_in` are unconditionally `const fn`.

Version publication happens outside the trie (for example behind a `Mutex` or `ArcSwap`).
0.6 gives both `sync::Radix` and `unsync::Radix` three allocation-free version-comparison
primitives:

- `new.ptr_eq(&old)` — `O(1)` root identity check.
- `new.shares_prefix(&old, prefix)` — checks in two lookups whether everything at `prefix`
  and below is still shared with `old` (use with a `Condvar` or async `Notify` when there
  are a few waiters).
- `new.for_each_changed(&old, &marks, |mark| ...)` — walks only nodes that differ between
  `old` and `new`, invoking the callback once for every entry in `marks` whose prefix is
  not shared (use when there are many watchers; work scales with the diff rather than the
  number of watchers).

**Before (0.5, with `features = ["watch"]`):**

```rust
let watch = snap.watch_prefix("config/");
// ... publish `next` ...
next.notify_changes_since(&snap);
watch.block_wait();
```

**After (0.6, no extra features or dependencies):**

```rust
// Few waiters: compare the newest published version against the one you saw.
if !newest.shares_prefix(&seen, "config/") {
  // Something at or below "config/" changed.
}

// Many waiters: keep marks in a second trie and notify only affected prefixes on publish.
newest.for_each_changed(&previous, &waiting_marks, |senders| {
  for tx in senders {
    let _ = tx.send(newest.clone());
  }
});
```

See [`examples/watch.rs`](examples/watch.rs) for complete working implementations of both
patterns using only `std`.

---

## 5. Unified `sync::Radix` and `sync::Txn`

In 0.5, `sync::Radix` was read-only and mutations were only available on `sync::Txn`,
which exposed a subset of read methods.

In 0.6:

- `sync::Radix` has the complete set of `&mut self` mutators (mutating uniquely owned
  nodes in place and copy-on-writing shared nodes without affecting any clone).
- `sync::Txn` wraps `sync::Radix` and implements `Deref<Target = sync::Radix>` and
  `DerefMut`, so every read, iterator, scan, version diff, and fallible `try_*` mutator
  works on `Txn` directly.
- `sync::Txn` also implements `Clone` (mid-transaction snapshot) and
  `From<sync::Radix<C, V, A>>` (moves an owned trie into a `Txn` without cloning).
- **Breaking:** Only `commit` remains an inherent method on `sync::Txn`; all other
  previously inherent methods (`allocator`, `len`, `is_empty`, `clear`, `get`,
  `contains`, `get_ancestor`, `strict_ancestor`, `has_ancestor`, `ancestors`,
  `descendants`, `descendants_inclusive`, `values`, `walk_path`, `walk_prefix`,
  `walk_prefix_strict`, `insert`, `remove`, `delete_exact`, `upsert_with`,
  `remove_descendants`, `delete_prefix`, `drain_descendants`, `drain_prefix`) are now
  called through `Deref` / `DerefMut` to `sync::Radix`. As a result, `allocator`, `len`,
  and `is_empty` are no longer `const fn`, and fully-qualified inherent calls such as
  `Txn::insert(&mut txn, ...)` must switch to method syntax (`txn.insert(...)`) or
  `sync::Radix::insert(&mut txn, ...)`.

---

## 6. `RadixKey` trait updates (`Stored`, `Component`, and `as_stored`)

- `RadixKey::Owned` is renamed to `RadixKey::Stored`, `RadixKey::to_owned` is renamed to
  `RadixKey::to_stored`, and `RadixKey::compare` takes `&Self::Stored` instead of
  `&Self::Owned`, so importing `RadixKey` does not collide with `ToOwned::to_owned` from
  the standard prelude (e.g. `.map(str::to_owned)`).
- `RadixKey::Stored` is now bound by [`Component`] instead of `Ord + Clone`. `Component`
  is sealed and automatically implemented for every `T: Ord + Clone` as well as `Utf8`.
  `RadixKey` impls for `[C]`, `Vec<C, A>`, and `[C; N]` as well as
  `FromIterator<(Vec<C>, V)>` (now on both `sync::Radix` and `unsync::Radix`) likewise
  use `C: Component` instead of `C: Ord + Clone`. Generic code over `C: Ord + Clone`
  should widen its bound to `C: Component` if it wants to support `Radix<Utf8, V>` as
  well.
- `RadixKey::as_stored(&self) -> Option<&[Self::Stored]>` was added with a default
  implementation returning `None`. Custom contiguous slice-backed keys can override it to
  enable whole-label comparisons during walks and inserts.

---

## 7. Fallible `try_*` mutators (new in 0.6)

Every mutator on `unsync::Radix`, `sync::Radix`, and `sync::Txn` now has a fallible
counterpart returning `Result<_, core::alloc::AllocError>`:

- `try_insert`
- `try_remove`
- `try_delete_exact`
- `try_upsert_with`
- `try_remove_descendants`
- `try_delete_prefix`
- `try_drain_descendants`
- `try_drain_prefix`

On `Err(AllocError)`, the trie, `len`, and every existing snapshot remain unchanged.

For `upsert_with` on a uniquely owned entry whose value does not lie in the edge
(anything other than an integer or float of at most 64 bits, `bool`, `char`, or `()`),
no removal room is allocated ahead of the closure so in-place updates work in a full
allocator; if the closure returns `None` or panics and joining two edge labels requires
memory that the allocator cannot provide (or if the allocator unwinds), the process
aborts. Use `try_upsert_with` in bounded arenas to keep `Err(AllocError)` instead.

[`Utf8`]: https://docs.rs/iradix/latest/iradix/struct.Utf8.html
[`Component`]: https://docs.rs/iradix/latest/iradix/trait.Component.html
