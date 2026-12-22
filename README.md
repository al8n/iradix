<div align="center">
<h1>iradix</h1>
</div>
<div align="center">

A persistent radix trie with structural sharing, custom keys and allocators, and `no_std + alloc` support.

[<img alt="github" src="https://img.shields.io/badge/github-al8n/iradix-8da0cb?style=for-the-badge&logo=Github" height="22">][Github-url]
<img alt="LoC" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fgist.githubusercontent.com%2Fal8n%2F327b2a8aef9003246e45c6e47fe63937%2Fraw%2Firadix" height="22">
[<img alt="Build" src="https://img.shields.io/github/actions/workflow/status/al8n/iradix/ci.yml?logo=Github-Actions&style=for-the-badge" height="22">][CI-url]
[<img alt="codecov" src="https://img.shields.io/codecov/c/gh/al8n/iradix?style=for-the-badge&token=6R3QFWRWHL&logo=codecov" height="22">][codecov-url]

[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-iradix-66c2a5?style=for-the-badge&labelColor=555555&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">][doc-url]
[<img alt="crates.io" src="https://img.shields.io/crates/v/iradix?style=for-the-badge&logo=data:image/svg+xml;base64,PD94bWwgdmVyc2lvbj0iMS4wIiBlbmNvZGluZz0iaXNvLTg4NTktMSI/Pg0KPCEtLSBHZW5lcmF0b3I6IEFkb2JlIElsbHVzdHJhdG9yIDE5LjAuMCwgU1ZHIEV4cG9ydCBQbHVnLUluIC4gU1ZHIFZlcnNpb246IDYuMDAgQnVpbGQgMCkgIC0tPg0KPHN2ZyB2ZXJzaW9uPSIxLjEiIGlkPSJMYXllcl8xIiB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHhtbG5zOnhsaW5rPSJodHRwOi8vd3d3LnczLm9yZy8xOTk5L3hsaW5rIiB4PSIwcHgiIHk9IjBweCINCgkgdmlld0JveD0iMCAwIDUxMiA1MTIiIHhtbDpzcGFjZT0icHJlc2VydmUiPg0KPGc+DQoJPGc+DQoJCTxwYXRoIGQ9Ik0yNTYsMEwzMS41MjgsMTEyLjIzNnYyODcuNTI4TDI1Niw1MTJsMjI0LjQ3Mi0xMTIuMjM2VjExMi4yMzZMMjU2LDB6IE0yMzQuMjc3LDQ1Mi41NjRMNzQuOTc0LDM3Mi45MTNWMTYwLjgxDQoJCQlsMTU5LjMwMyw3OS42NTFWNDUyLjU2NHogTTEwMS44MjYsMTI1LjY2MkwyNTYsNDguNTc2bDE1NC4xNzQsNzcuMDg3TDI1NiwyMDIuNzQ5TDEwMS44MjYsMTI1LjY2MnogTTQzNy4wMjYsMzcyLjkxMw0KCQkJbC0xNTkuMzAzLDc5LjY1MVYyNDAuNDYxbDE1OS4zMDMtNzkuNjUxVjM3Mi45MTN6IiBmaWxsPSIjRkZGIi8+DQoJPC9nPg0KPC9nPg0KPGc+DQo8L2c+DQo8Zz4NCjwvZz4NCjxnPg0KPC9nPg0KPGc+DQo8L2c+DQo8Zz4NCjwvZz4NCjxnPg0KPC9nPg0KPGc+DQo8L2c+DQo8Zz4NCjwvZz4NCjxnPg0KPC9nPg0KPGc+DQo8L2c+DQo8Zz4NCjwvZz4NCjxnPg0KPC9nPg0KPGc+DQo8L2c+DQo8Zz4NCjwvZz4NCjxnPg0KPC9nPg0KPC9zdmc+DQo=" height="22">][crates-url]
[<img alt="crates.io" src="https://img.shields.io/crates/d/iradix?color=critical&logo=data:image/svg+xml;base64,PD94bWwgdmVyc2lvbj0iMS4wIiBzdGFuZGFsb25lPSJubyI/PjwhRE9DVFlQRSBzdmcgUFVCTElDICItLy9XM0MvL0RURCBTVkcgMS4xLy9FTiIgImh0dHA6Ly93d3cudzMub3JnL0dyYXBoaWNzL1NWRy8xLjEvRFREL3N2ZzExLmR0ZCI+PHN2ZyB0PSIxNjQ1MTE3MzMyOTU5IiBjbGFzcz0iaWNvbiIgdmlld0JveD0iMCAwIDEwMjQgMTAyNCIgdmVyc2lvbj0iMS4xIiB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHAtaWQ9IjM0MjEiIGRhdGEtc3BtLWFuY2hvci1pZD0iYTMxM3guNzc4MTA2OS4wLmkzIiB3aWR0aD0iNDgiIGhlaWdodD0iNDgiIHhtbG5zOnhsaW5rPSJodHRwOi8vd3d3LnczLm9yZy8xOTk5L3hsaW5rIj48ZGVmcz48c3R5bGUgdHlwZT0idGV4dC9jc3MiPjwvc3R5bGU+PC9kZWZzPjxwYXRoIGQ9Ik00NjkuMzEyIDU3MC4yNHYtMjU2aDg1LjM3NnYyNTZoMTI4TDUxMiA3NTYuMjg4IDM0MS4zMTIgNTcwLjI0aDEyOHpNMTAyNCA2NDAuMTI4QzEwMjQgNzgyLjkxMiA5MTkuODcyIDg5NiA3ODcuNjQ4IDg5NmgtNTEyQzEyMy45MDQgODk2IDAgNzYxLjYgMCA1OTcuNTA0IDAgNDUxLjk2OCA5NC42NTYgMzMxLjUyIDIyNi40MzIgMzAyLjk3NiAyODQuMTYgMTk1LjQ1NiAzOTEuODA4IDEyOCA1MTIgMTI4YzE1Mi4zMiAwIDI4Mi4xMTIgMTA4LjQxNiAzMjMuMzkyIDI2MS4xMkM5NDEuODg4IDQxMy40NCAxMDI0IDUxOS4wNCAxMDI0IDY0MC4xOTJ6IG0tMjU5LjItMjA1LjMxMmMtMjQuNDQ4LTEyOS4wMjQtMTI4Ljg5Ni0yMjIuNzItMjUyLjgtMjIyLjcyLTk3LjI4IDAtMTgzLjA0IDU3LjM0NC0yMjQuNjQgMTQ3LjQ1NmwtOS4yOCAyMC4yMjQtMjAuOTI4IDIuOTQ0Yy0xMDMuMzYgMTQuNC0xNzguMzY4IDEwNC4zMi0xNzguMzY4IDIxNC43MiAwIDExNy45NTIgODguODMyIDIxNC40IDE5Ni45MjggMjE0LjRoNTEyYzg4LjMyIDAgMTU3LjUwNC03NS4xMzYgMTU3LjUwNC0xNzEuNzEyIDAtODguMDY0LTY1LjkyLTE2NC45MjgtMTQ0Ljk2LTE3MS43NzZsLTI5LjUwNC0yLjU2LTUuODg4LTMwLjk3NnoiIGZpbGw9IiNmZmZmZmYiIHAtaWQ9IjM0MjIiIGRhdGEtc3BtLWFuY2hvci1pZD0iYTMxM3guNzc4MTA2OS4wLmkwIiBjbGFzcz0iIj48L3BhdGg+PC9zdmc+&style=for-the-badge" height="22">][crates-url]
<img alt="license" src="https://img.shields.io/badge/License-Apache%202.0/MIT-blue.svg?style=for-the-badge&fontColor=white&logoColor=f5c076&logo=data:image/svg+xml;base64,PCFET0NUWVBFIHN2ZyBQVUJMSUMgIi0vL1czQy8vRFREIFNWRyAxLjEvL0VOIiAiaHR0cDovL3d3dy53My5vcmcvR3JhcGhpY3MvU1ZHLzEuMS9EVEQvc3ZnMTEuZHRkIj4KDTwhLS0gVXBsb2FkZWQgdG86IFNWRyBSZXBvLCB3d3cuc3ZncmVwby5jb20sIFRyYW5zZm9ybWVkIGJ5OiBTVkcgUmVwbyBNaXhlciBUb29scyAtLT4KPHN2ZyBmaWxsPSIjZmZmZmZmIiBoZWlnaHQ9IjgwMHB4IiB3aWR0aD0iODAwcHgiIHZlcnNpb249IjEuMSIgaWQ9IkNhcGFfMSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIiB4bWxuczp4bGluaz0iaHR0cDovL3d3dy53My5vcmcvMTk5OS94bGluayIgdmlld0JveD0iMCAwIDI3Ni43MTUgMjc2LjcxNSIgeG1sOnNwYWNlPSJwcmVzZXJ2ZSIgc3Ryb2tlPSIjZmZmZmZmIj4KDTxnIGlkPSJTVkdSZXBvX2JnQ2FycmllciIgc3Ryb2tlLXdpZHRoPSIwIi8+Cg08ZyBpZD0iU1ZHUmVwb190cmFjZXJDYXJyaWVyIiBzdHJva2UtbGluZWNhcD0icm91bmQiIHN0cm9rZS1saW5lam9pbj0icm91bmQiLz4KDTxnIGlkPSJTVkdSZXBvX2ljb25DYXJyaWVyIj4gPGc+IDxwYXRoIGQ9Ik0xMzguMzU3LDBDNjIuMDY2LDAsMCw2Mi4wNjYsMCwxMzguMzU3czYyLjA2NiwxMzguMzU3LDEzOC4zNTcsMTM4LjM1N3MxMzguMzU3LTYyLjA2NiwxMzguMzU3LTEzOC4zNTcgUzIxNC42NDgsMCwxMzguMzU3LDB6IE0xMzguMzU3LDI1OC43MTVDNzEuOTkyLDI1OC43MTUsMTgsMjA0LjcyMywxOCwxMzguMzU3UzcxLjk5MiwxOCwxMzguMzU3LDE4IHMxMjAuMzU3LDUzLjk5MiwxMjAuMzU3LDEyMC4zNTdTMjA0LjcyMywyNTguNzE1LDEzOC4zNTcsMjU4LjcxNXoiLz4gPHBhdGggZD0iTTE5NC43OTgsMTYwLjkwM2MtNC4xODgtMi42NzctOS43NTMtMS40NTQtMTIuNDMyLDIuNzMyYy04LjY5NCwxMy41OTMtMjMuNTAzLDIxLjcwOC0zOS42MTQsMjEuNzA4IGMtMjUuOTA4LDAtNDYuOTg1LTIxLjA3OC00Ni45ODUtNDYuOTg2czIxLjA3Ny00Ni45ODYsNDYuOTg1LTQ2Ljk4NmMxNS42MzMsMCwzMC4yLDcuNzQ3LDM4Ljk2OCwyMC43MjMgYzIuNzgyLDQuMTE3LDguMzc1LDUuMjAxLDEyLjQ5NiwyLjQxOGM0LjExOC0yLjc4Miw1LjIwMS04LjM3NywyLjQxOC0xMi40OTZjLTEyLjExOC0xNy45MzctMzIuMjYyLTI4LjY0NS01My44ODItMjguNjQ1IGMtMzUuODMzLDAtNjQuOTg1LDI5LjE1Mi02NC45ODUsNjQuOTg2czI5LjE1Miw2NC45ODYsNjQuOTg1LDY0Ljk4NmMyMi4yODEsMCw0Mi43NTktMTEuMjE4LDU0Ljc3OC0zMC4wMDkgQzIwMC4yMDgsMTY5LjE0NywxOTguOTg1LDE2My41ODIsMTk0Ljc5OCwxNjAuOTAzeiIvPiA8L2c+IDwvZz4KDTwvc3ZnPg==" height="22">

[<img alt="Discord" src="https://img.shields.io/discord/835936528140206122?style=for-the-badge&logo=discord&logoColor=white&label=Discord&color=7289da" height="22">][discord]

</div>

## Introduction

`iradix` is a persistent (immutable, copy-on-write) [radix trie] keyed by an
arbitrary sequence of *components*. Each mutation returns a logically new trie;
unchanged subtrees are physically shared between versions, so a [`clone`] and a
snapshot are O(1) and a write copies only the path it touches.

Version 0.5 requires **Rust 1.100**. Both the default `std` build and the
`alloc`-only build have **zero external dependencies**.

## Highlights

- **Bring-your-own-key.** [`RadixKey`] walks a key into components. A walk yields a
  **borrowed** `Component<'a>` and the trie stores an **owned** `Owned` (the trie's
  component type `C`); `to_owned` produces the owned form on `insert`, and `compare`
  orders a stored owned component against a walked borrowed one on descent. Each type
  keys on its natural element: sequences `[C]` / `Vec<C, A>` / `[C; N]` walk
  `&C` / store `C`; `str` / `String` → `char`; byte-addressed `OsStr` / `OsString` /
  `CStr` / `CString` and the integer types (`u8`…`u128`, `i8`…`i128`, big-endian and
  order-preserving within one integer type — a numeric trie must be homogeneous) → `u8`;
  `Path` / `PathBuf` walk borrowed `std::path::Component`s and store `OsString`
  **path components** (so `/a/b` is an ancestor of `/a/b/c` but not `/a/bc`); and
  references/smart pointers (`&K`, `&mut K`, `Cow<'_, K>`, `Box<K, A>`, `Rc<K>`,
  `Arc<K>`) forward transparently to `K`. For tries storing owned components such as
  `Radix<String, V>`, `Radix<Box<str>, V>`, `Radix<Arc<str>, V>`, or `Radix<Vec<u8>, V>`,
  [`BorrowedKey`] wraps borrowed or dereferenceable slices (`&[&str]`, `&[Cow<'_, str>]`,
  `&[&[u8]]`, …) for zero-allocation lookups without turbofish. **A walk —
  what `components()` does on every lookup, ancestor/descendant query, and removal —
  allocates nothing for every built-in key, `Path` / `PathBuf` included** (a slice key
  borrows `&C` and a `Path` yields borrowed components). Storing components or
  materializing a range bound can allocate inside the component itself, as for
  an `OsString` in a path key. Exact and longest-prefix queries require `C: Ord`.
  Mutations and reads that rebuild keys also require `C: Clone`. Each query accepts
  a key implementing `RadixKey<Owned = C>`. A `str` key and a `Vec<char>` key over
  the same characters address the same path.
- **Persistent + structurally shared.** A shared internal `node` core mutates in
  place at refcount 1 and copies only when a node is shared, so old snapshots are
  never disturbed. The reference-counting pointer is an internal detail.
- **Two ownership models.** [`unsync::Radix`] uses non-atomic reference counts
  (`!Send + !Sync`) and supports direct mutation through `&mut self`.
  [`sync::Radix`] uses atomic reference counts. Its immutable snapshots and
  transactions are `Send + Sync` when the component, value and allocator are all
  `Send + Sync`. Open a transaction with `txn()`, edit it and call `commit()`
  to obtain the next snapshot.
- **Path-compressed, ordered.** Edges live in the parent's `Vec`, sorted by their
  first component and located by binary search — no hashing.
- **Prefix queries.** Inclusive [`get_ancestor`] (longest covered prefix),
  [`strict_ancestor`], `ancestors`, `descendants`, and bulk `remove_descendants`
  / `drain_descendants` (strict) or `delete_prefix` / `drain_prefix`
  (node-inclusive).
- **Ordered queries.** `minimum` / `maximum`, `iter` / `keys` / `for (k, v) in &trie`,
  forward and reverse value iteration (`values` / `values_rev`, `descendants` /
  `descendants_rev`, plus node-inclusive `descendants_inclusive`), and key-ordered
  `(key, value)` cursors in both directions: `range` (any `RangeBounds`,
  double-ended) / `seek_lower_bound` ascending, and `range_rev` /
  `seek_reverse_lower_bound` descending. Key-carrying prefix and path walks —
  `walk_prefix` / `walk_prefix_strict` and `walk_path` (each with a `_rev` form) —
  mirror go-immutable-radix's `WalkPrefix` / `WalkPath`. All iterators implement
  `FusedIterator`, `Clone`, and `Debug`, with `DoubleEndedIterator`,
  `ExactSizeIterator`, and `as_slice()` where applicable.
- **Bring-your-own concurrency.** `iradix` ships no built-in concurrent holder.
  [`sync::Radix`] is an immutable, `O(1)`-clone tree, so you publish new versions
  yourself — the lock-free pattern wraps it in `arc_swap::ArcSwap<sync::Radix<…>>`:
  readers `load()` a wait-free snapshot, and a writer opens a `txn()`, `commit()`s
  the next tree, and publishes it with a compare-and-swap retry loop (so a write is
  never silently lost). A worked example ships in [`examples/sync.rs`](examples/sync.rs).
- **Watch (optional).** With the `watch` feature, observe changes: `watch(key)` /
  `watch_prefix(prefix)` (or `get_watch(key)`, which reads and arms against one
  immutable snapshot) return a `Watch` that resolves once a change to the key — or
  anything in its subtree — is *published* — block with `block_wait()` /
  `block_wait_timeout()`, or `await` `changed()` (runtime-agnostic, via
  `event-listener`; the `future` feature adds the bounded
  `changed_timeout::<R>()`). Notification is **at
  publish, not at commit** (the **commit → publish → notify** discipline): `commit`
  builds the next tree but fires nothing; the *winner* of publication then calls
  `notify_changes_since(&base)` (or folds both into `publish_to(&base, swap)`), so a
  tree that loses a CAS is discarded without waking anyone. That notify fires only
  the events of the nodes the new version replaced (the diff prunes pointer-equal
  subtrees, scanning the changed paths and their siblings — not the whole tree); a
  `Watch` is
  single-use, may
  over-notify (re-read to confirm), and is meant for a reload-and-re-arm loop. The
  feature is zero-cost when off. A worked example ships in
  [`examples/watch.rs`](examples/watch.rs).
- **`no_std` + `alloc`.** `std` and `alloc` are independent features.

## Installation

```toml
[dependencies]
iradix = "0.5"
```

For `no_std` (heap required):

```toml
[dependencies]
iradix = { version = "0.5", default-features = false, features = ["alloc"] }
```

## Borrowed component keys

Use [`BorrowedKey`] to query or mutate tries storing owned components (such as
`String`, `Box<str>`, `Arc<str>`, `Rc<str>`, `Vec<u8>`, or `PathBuf`) directly from
borrowed slices without allocating temporary owned components:

```rust
use iradix::{BorrowedKey, unsync::Radix};

let mut routes: Radix<String, u32> = Radix::new();
routes.insert(BorrowedKey::new(&["api", "v1", "users"]), 1);
routes.insert(BorrowedKey::new(&["api", "v1"]), 2);

assert_eq!(routes.get(BorrowedKey::new(&["api", "v1", "users"])), Some(&1));
assert_eq!(
  routes.get_ancestor(BorrowedKey::new(&["api", "v1", "posts"])),
  Some(&2)
);
```

## Allocators

Both tries accept an optional third type parameter `A: core::alloc::Allocator`.
`Radix::new()` and `Radix::default()` use `Global`. Use `new_in` to choose an
allocator and `allocator()` to borrow it from a trie or transaction.

```rust
use iradix::unsync::Radix;
use std::alloc::System;

let mut routes = Radix::new_in(System);
routes.insert(b"/api", 1);
let (key, value): (Vec<u8, System>, _) = routes.minimum().unwrap();
assert_eq!(routes.get(&key), Some(value));
assert_eq!(routes.insert(&key, 2), Some(1));
```

Nodes, labels longer than 16 components, child indexes, traversal stacks,
range bounds, reconstructed keys and drained values all use `A`. Returned
vectors keep their allocator and can outlive the trie. A key's allocator
can differ from the trie's. Allocations made by user keys, components,
values or callbacks remain under their own control.

`unsync::Radix::new_in` is a `const fn`, as is `sync::Radix::new_in` when
`watch` is disabled. Both defer root allocation until the first insertion.
Cloning a snapshot, opening a transaction, editing entries and creating
iterators require `A: Clone`. Exact lookups, longest-prefix matches and
`clear` work with a non-cloneable allocator.

With `watch`, `sync::Radix::new_in` allocates a shared slot for the empty
trie. Both construction and commit require `A: Clone`. Unwatched nodes,
the empty slot and notification buffers use only `A`. Arming a watch uses
the global allocator for the underlying `event-listener` event and listener.
With `future`, the first poll of `Watch::changed_timeout` also uses the
global allocator to box the runtime's timeout future.

## Examples

Runnable, self-contained examples live in [`examples/`](examples/):

| example | what it shows |
|---|---|
| [`unsync`](examples/unsync.rs) | `unsync::Radix` — exact lookup; longest-covered-prefix queries (`get_ancestor` / `strict_ancestor`); ordered queries (`minimum` / `maximum` / `range` / `seek_lower_bound`); node-inclusive prefix removal; and `O(1)` snapshot isolation. |
| [`sync`](examples/sync.rs) | `sync::Radix` — lock-free concurrent reads (`Send + Sync`); a one-shot `txn()` → edit → `commit()` and a batching `Txn` → `commit`; and the lock-free shared-holder pattern with `arc_swap::ArcSwap<sync::Radix<…>>` (load to read; txn → commit → CAS to publish). |
| [`watch`](examples/watch.rs) | the `watch` feature — `watch` / `watch_prefix` / `get_watch` returning a `Watch`; blocking `block_wait()` and async `changed().await`; the commit → publish → notify loop over an `ArcSwap` (`publish_to` on a winning CAS, a lost CAS waking nobody, and reload-and-re-arm). Run with `--features watch`. |

Run them with:

```sh
cargo run --example unsync
cargo run --example sync
cargo run --example watch --features watch
```

## Cargo features

| feature | default | effect |
|---|---|---|
| `std` | yes | links the real standard library. |
| `alloc` | no | `no_std` + heap (the `alloc`-as-`std` alias). Independent of `std`. |
| `watch` | no | observe key/prefix changes on the `sync` face: `watch` / `watch_prefix` / `get_watch` → blocking `Watch::{block_wait, block_wait_timeout}` (need `std`) or async `Watch::changed()` (a named `Changed` future; `no_std + alloc`), with publish-time notification via `notify_changes_since` / `publish_to`. Pulls `event-listener`. |
| `future` | no | runtime-agnostic async timeout: `Watch::changed_timeout::<R>(d)` (`R` = `TokioRuntime` / `SmolRuntime` / `WasmRuntime` / `EmbassyRuntime` / …) → `Result<(), Elapsed>`. Built on [`agnostic-lite`](https://docs.rs/agnostic-lite); re-exports the `RuntimeLite` trait as `iradix::RuntimeLite`. Implies `watch`; `no_std + alloc`. |
| `tokio` / `smol` | no | convenience: enable agnostic-lite's tokio / smol backend **and** re-export its runtime as `iradix::TokioRuntime` / `iradix::SmolRuntime` (each implies `future`), so a runtime is nameable from iradix alone. Other backends (`async-io` / `wasm` / `embassy`) — add `agnostic-lite` directly. |

`std` and `alloc` are independent (`std` does **not** imply `alloc`). The crate
always needs the heap, so the bare no-feature configuration does not compile —
build with at least `alloc`.

## Panic safety

`iradix` upholds the strong exception guarantee for the recoverable panic a
generic container can actually encounter: a panicking user `Clone`, `Ord`, or
`PartialEq`. If `insert`, `remove`, `remove_descendants`, or `drain_descendants`
unwinds because user code panicked, the trie is left exactly as it was — `len`
stays accurate, every previously stored key still resolves, and no stored value is
dropped or lost (a value-returning call either returns its value or leaves it in
place).

These guarantees assume that destructors and allocator operations, including
cloning the allocator, do not panic. A panicking destructor may leave a
mutation partially committed. A second panic during unwinding aborts the
process. Allocation requests use infallible collection APIs, so an allocation
error invokes the allocation error handler.

## Benchmarks

`benches/comparison.rs` measures iradix against [`radix_trie`], [`patricia_tree`],
[`qp-trie`], [`im`]'s `OrdMap`, and `std`'s `BTreeMap` across insert / get / iter /
remove / snapshot-then-insert, on random and path-like keysets — numbers and
methodology in [`benches/README.md`](benches/README.md). The shape of the results:
among *ordered* prefix maps iradix leads on insert/get/remove, and its
copy-on-write snapshot stays O(1) — a clone-then-insert runs in nanoseconds where
an ephemeral map deep-copies — which is the reason to reach for a persistent trie.

[`radix_trie`]: https://docs.rs/radix_trie
[`patricia_tree`]: https://docs.rs/patricia_tree
[`qp-trie`]: https://docs.rs/qp-trie
[`im`]: https://docs.rs/im

## `#![no_std]`

The crate is `no_std` with `alloc`. Build it with `--no-default-features
--features alloc`.

## License

<sup>
Licensed under either of <a href="LICENSE-APACHE">Apache License, Version
2.0</a> or <a href="LICENSE-MIT">MIT license</a> at your option.
</sup>

<br>

<sub>
Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
</sub>

[radix trie]: https://en.wikipedia.org/wiki/Radix_tree
[`RadixKey`]: https://docs.rs/iradix/latest/iradix/trait.RadixKey.html
[`BorrowedKey`]: https://docs.rs/iradix/latest/iradix/struct.BorrowedKey.html
[`unsync::Radix`]: https://docs.rs/iradix/latest/iradix/unsync/struct.Radix.html
[`sync::Radix`]: https://docs.rs/iradix/latest/iradix/sync/struct.Radix.html
[`get_ancestor`]: https://docs.rs/iradix/latest/iradix/unsync/struct.Radix.html#method.get_ancestor
[`strict_ancestor`]: https://docs.rs/iradix/latest/iradix/unsync/struct.Radix.html#method.strict_ancestor
[`clone`]: https://docs.rs/iradix/latest/iradix/unsync/struct.Radix.html#impl-Clone-for-Radix
[Github-url]: https://github.com/al8n/iradix/
[CI-url]: https://github.com/al8n/iradix/actions/workflows/ci.yml
[doc-url]: https://docs.rs/iradix
[crates-url]: https://crates.io/crates/iradix
[codecov-url]: https://app.codecov.io/gh/al8n/iradix/
[discord]: https://discord.gg/qtxyuRtzVJ
