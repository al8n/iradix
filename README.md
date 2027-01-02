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

Version 0.6 requires **Rust 1.100**. Both the default `std` build and the
`alloc`-only build have **zero external dependencies**.

## Highlights

- **Bring-your-own-key.** [`RadixKey`] walks a key into components. A walk yields a
  **borrowed** `Component<'a>` and the trie stores an **owned** `Stored` (the trie's
  component type `C`); `to_stored` produces the stored form on `insert`, and `compare`
  orders a stored owned component against a walked borrowed one on descent. Each type
  keys on its natural element: sequences `[C]` / `Vec<C, A>` / `[C; N]` walk
  `&C` / store `C`; `str` / `String` → `Utf8`; byte-addressed `OsStr` / `OsString` /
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
  borrows `&C` and a `Path` yields borrowed components). Storing components
  can allocate inside the component itself, as for an `OsString` in a path key. Every query accepts a key implementing
  `RadixKey<Stored = C>`, and `C` can be any type that is `Ord + Clone` (or [`Utf8`] for string tries).
- **Strings are strings.** A `Radix<Utf8, V>` takes `&str` keys, is sorted as `str` is,
  and gives its keys back as `String`s. [`Utf8`] is a byte of a string, so a trie of
  strings stays apart from one of other bytes.
- **Persistent + structurally shared.** A clone is an `O(1)` snapshot. An edit takes
  `&mut self`, changes in place what is shared with nobody, and copies what a snapshot
  shares, so old snapshots are never disturbed.
- **Two ownership models.** [`unsync::Radix`] uses non-atomic reference counts
  (`!Send + !Sync`). [`sync::Radix`] has the same functions with atomic counts, and is
  `Send + Sync` when the component, value and allocator all are. It also has
  transactions: `txn()` opens the next version of a trie that others may hold, and
  `commit()` finishes it.
- **Path-compressed, ordered.** A node is one block of memory with its edges in it, in
  the order of their first components. A byte is found at once, in a short list or in a
  table, and another component by binary search. No hashing. An integer or a float of at
  most 64 bits, a `bool`, a `char` or `()` as value lies in the edge that leads to it, and
  any other value in a node.
- **Prefix queries.** Inclusive [`get_ancestor`] (longest covered prefix),
  [`strict_ancestor`], `ancestors`, `descendants`, and bulk `remove_descendants`
  / `drain_descendants` (strict) or `delete_prefix` / `drain_prefix`
  (node-inclusive).
- **Ordered queries.** `minimum` / `maximum`, and iterators in the order of the keys:
  `iter`, `keys` and `values` over the whole trie, `range`, `values_range` and
  `seek_lower_bound` between two keys, `walk_prefix`, `walk_prefix_strict` and
  `descendants` below a prefix. All of them go from both ends, so `.rev()` gives the
  opposite order. `walk_path` and `ancestors` give what lies on the way to a key. The
  names are those of go-immutable-radix.
- **Scans that allocate nothing.** `next_ref` of `iter` and `range` lends a key and makes
  no copy. A `scan` has the memory that it needs in a [`Scratch`], which the next scan
  uses again. It can be in an allocator of your choice, and a scan reports it when that
  one is full.
- **What two versions have in common.** `shares_prefix` says whether two versions have the
  same entries below a prefix, by the nodes that they share: two lookups, however much
  lies there. `for_each_changed` finds, among many marked prefixes, those below which
  something was written. [`examples/watch.rs`](examples/watch.rs) waits for a change with
  them.
- **Bring-your-own concurrency.** `iradix` ships no built-in concurrent holder.
  A clone of a [`sync::Radix`] is an `O(1)` snapshot, so you publish new versions
  yourself — the lock-free pattern wraps it in `arc_swap::ArcSwap<sync::Radix<…>>`:
  readers `load()` a wait-free snapshot, and a writer opens a `txn()`, `commit()`s
  the next tree, and publishes it with a compare-and-swap retry loop (so a write is
  never silently lost). A worked example ships in [`examples/sync.rs`](examples/sync.rs).
- **`no_std` + `alloc`.** `std` and `alloc` are independent features.

## Installation

```toml
[dependencies]
iradix = "0.6"
```

For `no_std` (heap required):

```toml
[dependencies]
iradix = { version = "0.6", default-features = false, features = ["alloc"] }
```

## Strings

A trie of strings is a `Radix<Utf8, V>`. It takes every `str`-like key and gives
`String`s back. `next_ref` lends them instead, and `scan` does so in memory that you
keep:

```rust
use iradix::{Scratch, Utf8, unsync::Radix};

let mut users: Radix<Utf8, u32> = Radix::new();
for (name, id) in [("ada", 1), ("adam", 2), ("bob", 3)] {
  users.insert(name, id);
}
assert_eq!(users.minimum(), Some((String::from("ada"), &1)));

let mut below = users.walk_prefix("ad");
while let Some((name, id)) = below.next_ref() {
  println!("{name} has the number {id}");
}

let mut scratch = Scratch::new();
let mut scan = users.scan_prefix("b", &mut scratch).unwrap();
assert_eq!(scan.try_next().unwrap(), Some(("bob", &3)));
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

`new_in` takes a [`SharedAllocator`]: one whose clones are the same allocator, because
a trie frees with one clone what another one has given. `Global` is one, and so is
`System` with the feature `std`. Every other allocator can be used by reference (including
arenas that implement `Allocator` only by reference), or in an `Rc` or an `Arc`:

```rust
use iradix::unsync::Radix;
use std::alloc::System;

let mut routes = Radix::new_in(&System);
routes.insert(b"/api", 1);
assert_eq!(routes.insert(b"/api", 2), Some(1));
let drained: Vec<u32, &System> = routes.drain_prefix(b"/");
assert_eq!(drained, [2]);
```

Nodes, labels longer than 16 bytes (`16 / size_of::<C>()` components for non-zero-sized
`C`; zero-sized components stay inline) and drained values use `A`. A drained vector keeps
its allocator and can outlive the trie. A key's allocator can differ from the trie's.
Allocations made by user keys, components, values or callbacks remain under their own
control.

A read never asks `A` for memory, so a trie in an arena that is full can still be read.
An iterator has its path and the keys that it gives back in the global allocator, and a
`scan` has them in the allocator of its [`Scratch`].

`new_in` is a `const fn` on both tries and defers root allocation until the
first insertion. In generic code, edits, snapshots and transactions require
`A: SharedAllocator` too. Reads, `clear` and `commit` ask for nothing more than
`A: Allocator`.

## Examples

Runnable, self-contained examples live in [`examples/`](examples/):

| example | what it shows |
|---|---|
| [`unsync`](examples/unsync.rs) | `unsync::Radix` — exact lookup; longest-covered-prefix queries (`get_ancestor` / `strict_ancestor`); ordered queries (`minimum` / `maximum` / `range` / `seek_lower_bound`); node-inclusive prefix removal; and `O(1)` snapshot isolation. |
| [`sync`](examples/sync.rs) | `sync::Radix` — lock-free concurrent reads (`Send + Sync`); a one-shot `txn()` → edit → `commit()` and a batching `Txn` → `commit`; and the lock-free shared-holder pattern with `arc_swap::ArcSwap<sync::Radix<…>>` (load to read; txn → commit → CAS to publish). |
| [`watch`](examples/watch.rs) | Waiting for a change with the standard library alone: a condition variable and `shares_prefix` for a few waiters, and marks in a trie with `for_each_changed` for many. |

Run them with:

```sh
cargo run --example unsync
cargo run --example sync
cargo run --example watch
```

## Cargo features

| feature | default | effect |
|---|---|---|
| `std` | yes | links the real standard library. |
| `alloc` | no | `no_std` + heap (the `alloc`-as-`std` alias). Independent of `std`. |

`std` and `alloc` are independent (`std` does **not** imply `alloc`). The crate
always needs the heap, so the bare no-feature configuration does not compile —
build with at least `alloc`.

## Limits

- Keys can be nested to any depth. No operation takes more of the stack for a deep trie.
- A label has at most 2³¹ − 1 components, and a key that needs a longer one panics, in
  the `try_` functions too.
- A node has its edges in one block. So an edit under a snapshot copies all edges of each
  node on its way, 32 bytes for each, and counts one more link to each child. A copy of a
  node copies each label of more than 16 bytes as well. That is little for most nodes, and
  about 8 KiB for one with an edge for every byte, such as the root of a trie of random
  keys. A batch of edits pays it once.
- A node does not give room back when it loses edges. Edge labels do: when a label is
  split or collected, any half that fits in the edge moves back into it, and no label
  buffer stays more than twice as large as its label needs.
- A value that is an integer or a float of at most 64 bits, a `bool`, a `char` or `()`
  lies in the edge that leads to it. Any other value, an `Arc` too, has a block of its
  own.

## Panic safety

An edit does everything that can fail before it changes anything: it compares and
clones components, clones values, and allocates. If user code panics on the way, or
the allocator has no room, the entries, `len` and every snapshot are as they were.
This holds for `insert`, `remove`, `delete_exact`, `delete_prefix`,
`remove_descendants`, the `drain_` functions, and their `try_` forms.

`upsert_with` has one exception for values that do not lie in the edge (anything other
than an integer or float of at most 64 bits, `bool`, `char` or `()`). If no snapshot
shares the entry, the closure gets the value itself without a clone, and no room is
allocated ahead of the closure, so an in-place replacement works even in a full
allocator. If the closure panics then, that one entry is gone and the rest of the trie
is right. Removing that entry (when the closure returns `None` or panics) can need room
to join two edge labels; that room is allocated after the closure, and if the allocator
has no room or unwinds then, the process aborts because the old value is already gone
and no valid trie could be left behind. For a value that lies in the edge, the closure
always gets a copy, so a panic changes nothing.

`try_upsert_with` keeps the strong guarantee on allocation failure: it allocates any
removal room before moving a uniquely owned value into the closure, and if the
allocator is full it lends a clone instead (so an in-place replacement still succeeds,
and returning `None` returns `AllocError` with the trie unchanged).

What leaves the trie is dropped last. So a destructor that panics finds the trie
right, without the entries that were removed. Dropping a trie takes a constant part of
the stack and allocates nothing, however deep the trie is. If a destructor or the
allocator panics on the way, every other value is still dropped once and every other
block is freed. A second panic during unwinding aborts the process.

`insert` and the other edits call the allocation error handler if the allocator has no
room. Each of them has a form that returns an `AllocError` instead, such as
`try_insert`: for a trie in an arena that can be full.

## Migrating from 0.5 to 0.6

0.6 introduces several breaking changes:

- String tries use `Radix<Utf8, V>` instead of `Radix<char, V>` and return `String` /
  `&str` keys.
- All iterators are double-ended (`.rev()` replaces `*_rev()` and `Rev*`), and `iter()`
  returns `Iter` instead of `Range`.
- Custom allocators require [`SharedAllocator`] (`&alloc`, `Rc<A>`, `Arc<A>`, `Global`, or
  `System`), and reads allocate keys in the global allocator (or in a [`Scratch`]) rather
  than from `A`.
- The `watch` / `future` / `tokio` / `smol` features are replaced by `ptr_eq`,
  `shares_prefix`, and `for_each_changed` (zero external dependencies).
- `sync::Radix` supports in-place `&mut self` edits, and `sync::Txn` derefs to
  `sync::Radix`.

See [`MIGRATING.md`](MIGRATING.md) for side-by-side upgrade examples and
[`CHANGELOG.md`](CHANGELOG.md) for the complete list of changes.

## Benchmarks

`benches/comparison.rs` measures iradix against [`radix_trie`], [`patricia_tree`],
[`qp-trie`], [`im`]'s `OrdMap`, [`imbl`]'s `OrdMap`, [`rpds`]'s `RedBlackTreeMap`, and
`std`'s `BTreeMap` across `insert` / `get_hit` / `get_miss` / `iter` / `iter_arc` /
`range_10` / `remove` / `snapshot_insert`, on random and path-like keysets — methodology
and sample numbers in [`benches/README.md`](benches/README.md). Across the suite, iradix
leads all contenders on `insert`, on `get_hit` / `get_miss` over random keys, and on
`snapshot_insert` over shared-prefix paths (an O(1) copy-on-write clone + insert in ~115 ns
where an ephemeral `BTreeMap` deep-copies the whole map), and leads the persistent maps
(`im`, `imbl`, `rpds`) on almost every workload.

[`radix_trie`]: https://docs.rs/radix_trie
[`patricia_tree`]: https://docs.rs/patricia_tree
[`qp-trie`]: https://docs.rs/qp-trie
[`im`]: https://docs.rs/im
[`imbl`]: https://docs.rs/imbl
[`rpds`]: https://docs.rs/rpds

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
[`SharedAllocator`]: https://docs.rs/iradix/latest/iradix/trait.SharedAllocator.html
[`unsync::Radix`]: https://docs.rs/iradix/latest/iradix/unsync/struct.Radix.html
[`Utf8`]: https://docs.rs/iradix/latest/iradix/struct.Utf8.html
[`Scratch`]: https://docs.rs/iradix/latest/iradix/struct.Scratch.html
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
