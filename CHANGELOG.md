# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres
to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.6.0]

See [MIGRATING.md](MIGRATING.md) for a step-by-step guide from 0.5 to 0.6.

### Added

- `try_insert`, `try_remove`, `try_delete_exact`, `try_upsert_with`,
  `try_remove_descendants`, `try_delete_prefix`, `try_drain_descendants` and
  `try_drain_prefix`, on `unsync::Radix`, `sync::Radix` and `sync::Txn`. They return an
  `AllocError` when the allocator has no room, and the trie is as it was then.
- `sync::Radix` can be edited in place: it has all functions of `unsync::Radix`. A
  transaction is still the way to the next version of a trie that others hold.
- `sync::Txn` has all functions of a `Radix`, through `Deref` and `DerefMut`. It is
  `Clone`, and `From<sync::Radix>` takes a trie over without a clone.
- `FromIterator<(Vec<C>, V)>` for `unsync::Radix` (both faces now implement it for every
  `C: Component`, checking UTF-8 validity for `Utf8`).
- `SharedAllocator` (`unsafe trait SharedAllocator: Allocator + Clone`), implemented for
  `Global`, `System` (with `std`), `&'a A` (whenever `&'a A: Allocator`, including
  arenas that implement `Allocator` only by reference), and `Rc<A>` / `Arc<A>` (for any
  `A: Allocator + ?Sized`, with `target_has_atomic = "ptr"` for `Arc`).
- `Utf8`, a byte of a string, and `Component`, which is every type that is `Ord + Clone`
  and `Utf8`.
- `RadixKey::as_stored`: a key type whose components lie side by side can say so, and a
  trie then compares whole labels at once. All built-in keys of that kind do.
- `values_range`, a `range` without the keys, and `first_value` and `last_value`, which
  allocate nothing.
- `next_ref` and `next_back_ref` of `Iter` and `Range` lend the key.
- `ptr_eq`, `shares_prefix` and `for_each_changed` compare two versions by the nodes that
  they share, with `examples/watch.rs` showing how to wait for changes using `std` alone.
- `Scratch` and `Scan`, with `scan` and `scan_prefix` going through a range or a prefix in
  reusable memory and returning an `AllocError` when the scratch allocator cannot grow.

### Changed

- **BREAKING:** `str` and `String` keys have `Utf8` components instead of `char`s: their
  `RadixKey` impls now yield `Component<'a> = &'a Utf8` via `core::slice::Iter<'a, Utf8>`
  (instead of `char` via `core::str::Chars<'a>`) and store `Stored = Utf8`. A trie of
  strings is a `Radix<Utf8, V>` now. It is in the same order, and it gives its keys
  back as `String`s: `iter`, `keys`, `range`, `walk_prefix`, `walk_path`, `minimum` and
  `maximum` do. `[char]` and `Vec<char>` keys still have a `Radix<char, V>`.
- **BREAKING:** `RadixKey::Owned` is renamed to `RadixKey::Stored` (and bound by
  `Component` instead of `Ord + Clone`), `RadixKey::to_owned` is renamed to
  `RadixKey::to_stored`, `RadixKey::compare` takes `&Self::Stored`, and contiguous slice
  access is `RadixKey::as_stored`, so importing `RadixKey` does not collide with
  `ToOwned::to_owned` from the prelude. Read methods, `FromIterator`, `PathEntries`, and
  cursor iterator trait impls now bound on `C: Component` (requiring `Ord + Clone` for
  non-`Utf8` components; `Clone` on `Values` and `Descendants` requires `C: Clone`
  instead of `A: Clone`).
- **BREAKING:** `sync::Txn` exposes all methods except `commit` through `Deref` /
  `DerefMut` to `sync::Radix` rather than as inherent methods: `allocator`, `len` and
  `is_empty` are no longer `const`, and fully-qualified `Txn::*` calls move to
  `sync::Radix::*` or method syntax.
- **BREAKING:** Every iterator goes from both ends, so there is none for the opposite
  order any more. `RevValues`, `RevDescendants` and `RevRange` are gone, and the
  functions that made them:

  | before | now |
  |---|---|
  | `values_rev()` | `values().rev()` |
  | `descendants_rev(key)` | `descendants(key).rev()` |
  | `range_rev(range)` | `range(range).rev()` |
  | `seek_reverse_lower_bound(key)` | `range((Unbounded, Included(key))).rev()` |
  | `walk_prefix_rev(key)` | `walk_prefix(key).rev()` |
  | `walk_prefix_strict_rev(key)` | `walk_prefix_strict(key).rev()` |
  | `walk_path_rev(key)` | `walk_path(key).rev()` |
- **BREAKING:** `new_in`, snapshots and edits ask for a `SharedAllocator`. This new trait
  is for an allocator whose clones are the same allocator: a trie frees with one of them
  what another one has given, and `Allocator + Clone` does not promise that this is right.
  `Global` is such an allocator, and `System` is one with the feature `std`. Every other
  one can be used by reference, `Radix::new_in(&arena)`, or in an `Rc` or an `Arc`.
- **BREAKING:** A read asks nothing of the trie's allocator any more. Iterators and the
  keys that they give back are in the global allocator: a key is a `Vec<C>` and no
  `Vec<C, A>`. Reads ask for nothing more than `A: Allocator`, and `Ancestors` and
  `PathEntries` have no parameter for one.
- **BREAKING:** `iter` and `<&Radix as IntoIterator>::IntoIter` now return a dedicated
  `Iter` type (instead of `Range`), which implements `ExactSizeIterator` and
  `DoubleEndedIterator`. `Keys` likewise implements `ExactSizeIterator` and
  `DoubleEndedIterator`.
- The two ends of an iterator meet at the address of a value. So it compares no keys on
  the way, and keeps no copy of a bound.
- An edit copies each node that a snapshot shares once, with the change already in the
  copy. A removal under a snapshot allocates between a third and an eighth of what it
  did, and an insertion moves the halves of a label that it splits, keeping any short
  label in the edge and every label buffer at most twice as large as its label needs.
- A node is one block of memory with its edges in it. The edge for a byte is found at
  once, in a list of 16 or in a table of 256, and nothing else of the node is read on the
  way. An edge with a label of up to 16 bytes takes 32 bytes. A node keeps its room when
  it loses edges.
- A value that is an integer or a float of at most 64 bits, a `bool`, a `char` or `()`
  lies in the edge that leads to it, and its entry needs no block of its own.
  `upsert_with` copies such a value for the closure, so there a closure that panics
  changes nothing.
- Everything that can fail in an edit comes before the first change, the allocator's
  calls too — except in `upsert_with` on a uniquely owned value that does not lie in the
  edge, which allocates no removal room ahead of the closure (so in-place updates work in
  a full allocator) and aborts if joining labels fails or unwinds after the closure
  returns `None` or panics. `try_upsert_with` still reserves ahead of the closure
  (falling back to lending a clone when full) and leaves the trie unchanged on
  `AllocError`.
- `sync::Radix::new` and `new_in` are `const` in every build, and `Txn::commit` asks for
  nothing more than `A: Allocator`.
- No feature brings a dependency any more: `std` and `alloc` are left.
- The values of a trie that is dropped go in another order. It was never promised.

### Removed

- **BREAKING:** `Ancestors::as_slice` and `PathEntries::as_slice` are removed so future
  releases can yield ancestors lazily without breaking the API; use `.collect()` where a
  slice is needed.
- **BREAKING:** The feature `watch` is gone, and with it `future`, `tokio` and
  `smol`. Whether somebody has to be woken is known where versions are published,
  not in the trie: a node can be part of two published versions, or come back.
  Compare the version that you publish with the one before it:
  `new.shares_prefix(&old, prefix)`. The example `watch` waits for a change in this
  way, with the standard library alone. radex has watches on top of this.

### Fixed

- Dropping or clearing a trie, and counting what a bulk removal takes, no longer
  recurse once for each level: a trie of any depth goes in a constant part of the
  stack, without an allocation. If a destructor or a deallocation unwinds, every
  other value is still dropped once and every other block is freed.
- No edit recurses once for each level: keys can be nested to any depth.
- A destructor that unwinds in a removal leaves the trie right.

## [0.5.0]

### Added

- Forwarding `RadixKey` implementations for references and smart pointers: `&K`,
  `&mut K`, `Cow<'_, K>`, `Rc<K>`, and `Arc<K>` (when `target_has_atomic = "ptr"`),
  plus generalization of `Box<[C], A>` to `Box<K, A>` for any `K: RadixKey + ?Sized`
  (automatically supporting `Box<str, A>`, `Box<CStr, A>`, `Box<OsStr, A>`, and
  `Box<Path, A>`).
- `BorrowedKey<B, C>` (`#[repr(transparent)]` unsized key adapter over `[B]`) and
  `BorrowedKeyIter<'a, B>`, allowing zero-allocation lookups, prefix walks, and
  mutations on tries storing owned components (such as `Radix<String, V>`,
  `Radix<Box<str>, V>`, `Radix<Arc<str>, V>`, `Radix<Vec<u8>, V>`, `Radix<PathBuf, V>`,
  or custom types) from borrowed slices like `BorrowedKey::new(&["api", "v1"])` or
  `&[Cow<'_, str>]` without turbofish.
- Ergonomic collection entry points on both `sync::Radix` and `unsync::Radix`:
  `iter()` (ascending `(Vec<C, A>, &V)` over the full trie), `keys()` returning
  `Keys<'_, C, V, A>`, and `IntoIterator for &Radix<C, V, A>`.
- Standard iterator traits and helpers across all public iterators (`Values`,
  `RevValues`, `Descendants`, `RevDescendants`, `Ancestors`, `PathEntries`, `Range`,
  `RevRange`, `Keys`, and `BorrowedKeyIter`):
  - `#[must_use]`, `FusedIterator`, `Clone` (with minimal bounds), `Debug`, custom
    `fold`/`rfold`, and tight `size_hint()` bounds everywhere.
  - `DoubleEndedIterator`, `ExactSizeIterator`, O(1) `count`, `last`, `nth`/`nth_back`,
    and `as_slice()` on `Ancestors` and `PathEntries`.
  - `ExactSizeIterator`, exact `size_hint()`, and O(1) `count` on `Values` and
    `RevValues`, plus lazy-back `DoubleEndedIterator` and O(depth) `last` on `Values`.
  - Lazy-back `DoubleEndedIterator` and O(depth) `last` on `Range` (covering `iter`,
    `range`, `seek_lower_bound`, `walk_prefix`, and `walk_prefix_strict`) and `Keys`.
  - `pub const fn as_slice(&self) -> &'a [B]` and forwarded `fold`/`rfold` on
    `BorrowedKeyIter<'a, B>`.

### Changed

- **BREAKING (semver / method resolution):** The blanket forwarding `RadixKey`
  implementations on `&K`, `&mut K`, `Box<K, A>`, `Cow<'_, K>`, `Rc<K>`, and `Arc<K>`
  carry three compatibility notes (hence the `0.5.0` minor bump):
  - `&K`, `&mut K`, and `Box<K, A>` are `#[fundamental]` types (RFC 1105); downstream
    crates that previously implemented `RadixKey` for both a local key `Local` and
    `&Local`, `&mut Local`, or `Box<Local>` will hit `E0119` and should delete the
    now-redundant wrapper impls.
  - Calling `s.components()` on a nested reference `s: &&'a K` resolves to
    `<&K as RadixKey>::components(s)` and ties the returned iterator's lifetime to the
    outer borrow rather than `'a`; write `(*s).components()` to retain `'a`.
  - When `RadixKey` is in scope, calling `.components()` on `Box<K, A>`, `Rc<K>`,
    `Arc<K>`, or `Cow<'_, K>` dispatches to the wrapper's `RadixKey::components`
    before autodereferencing to an inherent `K::components()` method; dereference
    explicitly (`(*wrapper).components()` on a by-value smart pointer, or
    `(**wrapper).components()` on a reference to one) to select an inherent method on
    `K`.

## [0.4.0]

### Added

- Both tries support `core::alloc::Allocator` through `Radix::new_in`. Tries and
  transactions expose `allocator()`. Traversal buffers, reconstructed keys and
  drained values use the selected allocator.
- `RadixKey` accepts `Vec<C, A>` and `Box<[C], A>` with any allocator.

### Changed

- The minimum supported Rust version is 1.100.
- Nodes use strong-only reference counts. Links stay one word regardless of
  allocator size. Edge labels keep up to 16 components inline.
- Empty-position watch slots and notification buffers use the trie allocator.
  Arming a watch still uses the global allocator for the event and listener.

### Removed

- Removed the `triomphe` feature and the `archery`, `triomphe` and `smallvec`
  dependencies. The default and `alloc`-only builds have no external dependencies.

## [0.3.1]

### Added

- **Single-descent `upsert_with`** on `sync::Txn` and `unsync::Radix` — updates an existing value or inserts a new entry in one trie traversal without double lookup, validating key ordering after user callbacks.
- **Zero-clone `delete_exact`** on `sync::Txn` and `unsync::Radix` — deletes an exact key without cloning or returning the removed value (enabling zero-clone bulk removal in downstream crates such as `radex`).
- **Cross-OS benchmark, ABBA A/B, and Callgrind instruction-count CI workflow** (`.github/workflows/benchmark.yml`).

### Changed

- **Lazy tagged `WatchSlot`** (`watch` feature) — avoids eager `Arc` / `Event` allocation on unwatched nodes, reducing memory footprint and node copy overhead on the non-watched path.

## [0.3.0]

### Changed

- **BREAKING — `RadixKey` redesign for allocation-free walks.** The trait now
  distinguishes the **borrowed** component yielded while walking a key from the
  **owned** component the trie stores, so a walk (every lookup, ancestor/descendant
  query, and removal) borrows straight from the key and allocates *nothing* — only
  `insert` turns a walked component into its owned form. The old single
  `type Component` plus `fn components(&self) -> impl Iterator<Item: Borrow<Component>>`
  is replaced by:
  - `type Component<'a>: Clone` — the zero-copy borrowed component yielded by the walk;
  - `type Owned: Ord + Clone` — the owned component the trie stores (this is the trie's
    `C`; a `Radix<C, V>` method bound is now `RadixKey<Owned = C>`, was
    `RadixKey<Component = C>`);
  - `type Iter<'a>: Iterator<Item = Component<'a>>` — the nameable walk iterator;
  - `fn components(&self) -> Self::Iter<'_>`;
  - `fn to_owned(c: Self::Component<'_>) -> Self::Owned` — used only on the `insert`
    path (the sole allocation of the key walk);
  - `fn compare(owned: &Self::Owned, walked: Self::Component<'_>) -> Ordering` — the
    descent step, comparing a stored owned component against a walked borrowed one; it
    must agree with `Owned: Ord`.
- **`Path` / `PathBuf` walks are now allocation-free.** Previously `Path`/`PathBuf`
  decomposed to an owned `OsString` per component *on every walk* (including reads);
  now the walk yields borrowed `std::path::Component`s (`Component<'a> =
  std::path::Component<'a>`, `Iter<'a> = std::path::Components<'a>`) and only `insert`
  allocates — one `OsString` (`Owned = OsString`) per **stored** component, never on a
  read. `compare` bridges a stored `OsString` and a walked `Component` through their
  common `OsStr`. `Path::components` normalization semantics are unchanged (a leading
  `.` and any `..` are preserved). A `Path`-keyed trie is still `Radix<OsString, V>`.
- All built-in impls migrated to the new shape, preserving their exact semantics: slice
  keys (`[C]`, `Vec<C>`, `[C; N]`, `Box<[C]>`) yield `&C` / store `C`; `str` / `String`
  yield and store `char`; `CStr` / `CString` / `OsStr` / `OsString` yield `&u8` /
  store `u8`; the integer types yield `u8` by value / store `u8` (same big-endian,
  order-preserving-within-one-type encoding).
- **Node layout: inline short edge labels.** An edge's path-compressed label is
  now stored inline in its parent node when short (up to 16 components), spilling
  to the heap only past that — removing the per-edge heap buffer that every
  copy-on-write node clone previously paid. Snapshot-then-insert on low-shared-prefix
  keys drops ~64%.
- **Adaptive packed first-component index.** A node wider than 8 children keeps a
  dense array mirroring each edge's first component, so the descent binary-search
  scans packed components instead of striding over edges; narrow nodes search the
  edges directly and clone with no extra allocation. Lookups drop 10–48% across the
  comparison workloads.
- **Single-pass `remove`.** `remove` no longer walks the key twice (a read-only
  existence check and then a mutating descent): one lazy-copy descent mutates
  uniquely-owned nodes in place, copies only genuinely shared path nodes on the
  found path, and a miss still clones nothing. Removals drop 20–46%. The strong
  exception guarantee is unchanged (`len` and the structural splice commit at the
  root, after all user code has run), and mutator debug assertions run no user
  code.

### Added

- **Comparison benchmark suite** (`benches/comparison.rs`) against `radix_trie`,
  `patricia_tree`, `qp-trie`, `im::OrdMap`, and `BTreeMap` — six operation groups
  over random and path-like keysets, with results and methodology in
  [`benches/README.md`](benches/README.md).
- `smallvec` dependency (internal only — the inline label representation; no
  public-API change).

## [0.2.2]

### Added

- use `triomphe::Arc` to replace all `std::sync::Arc` usage when `triomphe` feature is enabled
- add descending ordered queries `range_rev` / `seek_reverse_lower_bound` and node-inclusive `descendants_inclusive` (go-immutable-radix parity)
- add key-carrying `(key, value)` walks `walk_prefix` / `walk_prefix_strict` / `walk_path` (each with a `_rev` form) — go's `WalkPrefix` / `WalkPath`
- add `RadixKey` impls for `String`, `Box<[C]>`, `[C; N]`, `CStr` / `CString`, the integer types (`u8`…`u128` / `i8`…`i128`, big-endian order-preserving within one integer type — numeric tries must be homogeneous), byte-keyed `OsStr` / `OsString`, and component-keyed `Path` / `PathBuf`

## [0.2.0]

### Added

- **`triomphe` feature** (off by default) — back the `sync` face with
  [`triomphe`](https://docs.rs/triomphe)'s `Arc` (a more compact atomic refcount with
  no weak count) instead of `std::sync::Arc`, through archery's `ArcTK` pointer kind.
  `sync::Radix` keeps the same public API and `Send + Sync`, so it is a drop-in,
  opt-in swap; `no_std + alloc`.

- **`watch` feature** (off by default) — observe key/prefix changes across
  published versions on the `sync` face. `sync::Radix::watch(key)` /
  `watch_prefix(prefix)` (and `get_watch(key)`, which reads the value and arms a
  watch against one immutable snapshot) return a `Watch` that resolves once a
  change to the watched key — or anything in its subtree — is *published* —
  blocking via `Watch::block_wait()` / `block_wait_timeout()` (need `std`) or async
  via the named `Watch::changed()` future (works on `no_std + alloc`), built on
  `event-listener`. The optional **`future` feature** adds a runtime-agnostic
  async timeout — `Watch::changed_timeout::<R>(d)` (`R` = `TokioRuntime` /
  `SmolRuntime` / `WasmRuntime` / `EmbassyRuntime` / …) resolving `Ok(())` on change
  or `Err(Elapsed)` on timeout — while staying `no_std + alloc`. The feature brings
  the `RuntimeLite` trait, re-exported as `iradix::RuntimeLite`. Convenience `tokio` /
  `smol` features enable that backend and re-export its runtime (`iradix::TokioRuntime`
  / `iradix::SmolRuntime`), so a runtime is nameable from iradix alone; other backends
  are reached through a direct `agnostic-lite` dependency.
  Notification is **at publish, not at commit**, following the
  **commit → publish → notify** discipline: `Txn::commit` builds the next tree but
  fires nothing; after that tree wins publication (e.g. a successful
  `ArcSwap::compare_and_swap`) the winner calls `Radix::notify_changes_since(&base)`
  — or folds the publish and notify into one `Radix::publish_to(&base, swap)`. This
  is sound under lock-free CAS: a tree that loses the race is discarded without ever
  notifying, so a lost CAS cannot strand or falsely wake a watcher. A `Watch` is
  edge-triggered against the snapshot it was armed on and single-use; it **may
  over-notify** (a descendant or merge change can wake a key watcher — re-read to
  confirm) and never under-notifies (given non-panicking key comparisons and async
  wakers — a panic in either during notification is out of scope, like a panicking
  `Drop`), so use it in a reload-and-re-arm loop to track a key across versions. Each node carries its own change channel; the publish-time
  diff fires the events of replaced nodes via a pointer-identity walk that prunes
  pointer-equal subtrees (work scales with the changed paths and their siblings —
  the replaced nodes plus the direct children scanned at each — not the whole tree);
  the mutation path is unchanged and a non-`watch` build is byte-identical. Pulls
  an optional `event-listener` dependency. With `watch`, `Radix::new` is not `const`
  (it allocates the shared empty-position channel). Worked example:
  `examples/watch.rs`.

## [0.1.0]

Initial release: a generic, persistent (copy-on-write) radix trie with structural
sharing — bring-your-own-key, `no_std + alloc`, parameterized over `Rc` / `Arc`.

### Bring-your-own-key

- `RadixKey` trait. `Component` is the owned, `Sized` element the trie stores;
  `components()` yields anything `Borrow<Component>`, so a lookup walks its key
  lazily — allocation-free for these foundational impls (a `[u8]` walk borrows `&u8`
  and copies nothing; a key type's own `components()` may allocate). Foundational impls for `[C]`,
  `Vec<C>`, and `str` (char-addressed). An *unsized* component (e.g.
  `Component = str`) is not supported — use an owned component (`String`, or a
  cheap-clone newtype segment). `components()` must be deterministic (the same
  sequence on every call) — the trie may walk a key more than once per operation; a
  non-deterministic impl is a logic error, like an inconsistent `Ord`/`Hash`.

### Structure

- A persistent copy-on-write radix trie with structural sharing, split into two
  public faces over one shared internal algorithm core (the reference-counting
  pointer is an internal detail, never in the public API):
  - `unsync::Radix<C, V>` — `Rc`-backed, `!Send`; a direct `&mut self` copy-on-write
    handle; `.clone()` is an `O(1)` structurally-shared snapshot.
  - `sync::Radix<C, V>` — `Arc`-backed, `Send + Sync` (auto-derived); an **immutable
    persistent tree** (go-immutable-radix's `Tree`) with cross-thread-shareable
    snapshots. Writes are via a `Txn` (`sync::Txn<C, V>`, an owned working copy —
    open with `txn()`, edit, then `commit()` into the next tree); there are no one-op
    `&self` mutators. Build one in bulk from `(Vec<C>, V)` pairs via `FromIterator`.
- Path-compressed edges held in the parent's `Vec`, sorted by first component and
  located by binary search — no hashing.

### Reads (`V`-bound-free, return `&V`)

- `get`, `contains`, `len`, `is_empty`.
- Prefix queries: `get_ancestor` (inclusive — the longest covered prefix),
  `strict_ancestor`, `has_ancestor`, `ancestors`, `descendants`.

### Ordered queries

- `minimum` / `maximum`: the smallest / largest key (component order) and its value.
- `values` / `values_rev` and `descendants` / `descendants_rev`: forward and
  reverse value iteration in key order.
- `range`: every `(key, value)` whose key lies within any `RangeBounds`, ascending,
  honoring every `Included` / `Excluded` / `Unbounded` combination on both ends.
- `seek_lower_bound`: a forward cursor at the first entry with key `>= key`.

  Ordered queries reconstruct keys as `Vec<C>`; value-only iterators stay
  decompose-only.

### Mutators (`C: Ord + Clone`, `V: Clone`)

The same set on every write face — `&mut self` on `unsync::Radix` and `sync::Txn`
(`sync::Radix` writes go through a `sync::Txn`, never one-op `&self` mutators):

- `insert`, `remove`, `clear`.
- Strict — keep the value at the key: `remove_descendants` (count) /
  `drain_descendants` (values).
- Node-inclusive — remove the key too (go-immutable-radix's `DeletePrefix`):
  `delete_prefix` (count) / `drain_prefix` (values, ascending).

  Removal clones no *removed* value; only retained values on the copied
  copy-on-write path may be cloned, as in every mutator.

  Every mutator traverses the key lazily rather than pre-materializing a whole-key
  `Vec`. The removal mutators — `remove` / `remove_descendants` / `drain_descendants` /
  `delete_prefix` / `drain_prefix` — allocate nothing for the key; `insert` walks
  lazily too but stores the unmatched suffix as an owned edge label (a `Box<[C]>`), as
  any radix insert must. All preserve the no-copy-on-absent guarantee — an absent key
  or prefix triggers no copy-on-write at all.

### Concurrency & `no_std`

- No built-in concurrent holder: `sync::Radix` is an immutable, `O(1)`-clone tree,
  so lock-free sharing is the user's `arc_swap::ArcSwap<sync::Radix<…>>` — readers
  `load()` a wait-free snapshot; a writer opens a `txn()`, `commit()`s the next
  tree, and publishes it with a compare-and-swap retry loop (a worked example ships
  in `examples/`). `unsync::Radix` stays the direct `&mut self` copy-on-write handle.
- `no_std` with independent `std` and `alloc` features (the crate always needs the
  heap; `std` does not imply `alloc`).

### Panic safety

Strong exception guarantee against a panicking user `Clone` / `Ord` / `PartialEq`:
an unwind leaves the trie and `len` consistent and never drops or loses a returned
value. Panicking `Drop` and allocation failure are out of scope — both abort while
unwinding, matching the standard library.

[Unreleased]: https://github.com/al8n/iradix/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/al8n/iradix/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/al8n/iradix/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/al8n/iradix/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/al8n/iradix/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/al8n/iradix/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/al8n/iradix/compare/v0.2.0...v0.2.2
[0.2.0]: https://github.com/al8n/iradix/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/al8n/iradix/releases/tag/v0.1.0
