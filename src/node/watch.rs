use core::sync::atomic::{AtomicPtr, Ordering as AtomicOrdering};
use std::boxed::Box;

use event_listener::{Event, EventListener};

use super::*;

/// Low-bit tag on [`WatchSlot::state`] marking the slot as fired (sticky).
///
/// Sound because [`Event`] has alignment >= 2 (verified at compile time), so any
/// valid `Box<Event>` pointer has bit 0 cleared.
const FIRED: usize = 1;

/// A node's change channel for the `watch` feature: a single tagged
/// [`AtomicPtr<Event>`] that stays `null` (zero heap allocation, one word inline)
/// until a reader actually arms a [`Watch`](crate::sync::Watch) on this node.
///
/// Arming allocates the underlying `event-listener` event through the global
/// allocator. Unwatched nodes, the shared empty-position slot and all
/// change-collection buffers use the trie's allocator exclusively.
///
/// # State encoding
///
/// - `null` (`0`): unarmed, not fired.
/// - `FIRED` (`1`, no provenance): fired while unarmed; subsequent listeners see
///   the sticky bit immediately without allocating an [`Event`].
/// - `ptr` (even, non-null): armed `Box<Event>`, not yet fired.
/// - `ptr | FIRED` (odd, `> 1`, provenance preserved via [`pointer::map_addr`]):
///   armed `Box<Event>` that has been fired and woken; kept alive until `Drop` so
///   concurrent readers in [`listen`](Self::listen) never observe a dangling `&Event`.
///
/// The sticky `FIRED` bit closes the lost-wakeup race: a watcher arms a listener
/// and then re-checks the bit, while the publish-time notify sets the bit *before*
/// notifying. The flag is sound precisely because firing happens at *publish*, not
/// at commit: a node is fired only once the published transition replaced it, so
/// "fired ⟺ superseded".
///
/// Notification is **all-or-nothing per transition**: the publish-time diff
/// ([`Root::collect_changes`]) first *collects* every changed node's slot and only
/// then fires them, so a panicking user `Ord`/`PartialEq` during the (fallible)
/// collect walk aborts it with nothing fired for that transition.
pub(crate) struct WatchSlot {
  state: AtomicPtr<Event>,
}

impl WatchSlot {
  #[inline]
  pub(crate) const fn new() -> Self {
    const {
      assert!(core::mem::align_of::<Event>() >= 2);
    }
    Self {
      state: AtomicPtr::new(core::ptr::null_mut()),
    }
  }

  /// Arms a listener, then re-checks the sticky `FIRED` bit. Returns `None` if the
  /// slot was *already* fired (in which case the caller must not block, and no
  /// `Event` is allocated if the slot fired before anyone watched it).
  #[inline]
  pub(crate) fn listen(&self) -> Option<EventListener> {
    let mut cur = self.state.load(AtomicOrdering::Acquire);
    let event_ptr = loop {
      if cur.addr() & FIRED != 0 {
        return None;
      }
      if !cur.is_null() {
        break cur;
      }
      let fresh = Box::into_raw(Box::new(Event::new()));
      match self.state.compare_exchange(
        core::ptr::null_mut(),
        fresh,
        AtomicOrdering::AcqRel,
        AtomicOrdering::Acquire,
      ) {
        Ok(_) => break fresh,
        Err(observed) => {
          // SAFETY: `fresh` was never published to any other thread.
          unsafe {
            drop(Box::from_raw(fresh));
          }
          cur = observed;
        }
      }
    };

    // SAFETY: `event_ptr` is non-null, properly aligned (`FIRED` bit is 0), came
    // from `Box::into_raw`, and stays live until `Drop for WatchSlot` (`&mut self`).
    let event = unsafe { &*event_ptr };
    let listener = event.listen();
    if self.state.load(AtomicOrdering::Acquire).addr() & FIRED != 0 {
      None
    } else {
      Some(listener)
    }
  }

  /// Marks the slot fired (sticky) and wakes every current listener. For unwatched
  /// nodes, sets the `FIRED` sentinel with zero heap allocation and no `Event` wake.
  #[inline]
  pub(crate) fn fire(&self) {
    let mut cur = self.state.load(AtomicOrdering::Acquire);
    loop {
      if cur.addr() & FIRED != 0 {
        return;
      }
      let next = if cur.is_null() {
        core::ptr::without_provenance_mut(FIRED)
      } else {
        cur.map_addr(|a| a | FIRED)
      };
      match self.state.compare_exchange_weak(
        cur,
        next,
        AtomicOrdering::AcqRel,
        AtomicOrdering::Acquire,
      ) {
        Ok(_) => {
          if !cur.is_null() {
            // SAFETY: `cur` is non-null, properly aligned (`FIRED` bit was 0), came
            // from `Box::into_raw`, and stays live until `Drop for WatchSlot`.
            let event = unsafe { &*cur };
            event.notify(usize::MAX);
          }
          return;
        }
        Err(observed) => cur = observed,
      }
    }
  }
}

impl Drop for WatchSlot {
  fn drop(&mut self) {
    let ptr = *self.state.get_mut();
    let raw = ptr.map_addr(|a| a & !FIRED);
    if !raw.is_null() {
      // SAFETY: `raw` came from `Box::into_raw` with provenance preserved through
      // `map_addr`, and `&mut self` guarantees exclusive access on drop.
      unsafe {
        drop(Box::from_raw(raw));
      }
    }
  }
}

impl<P, C, V, A> Node<P, C, V, A>
where
  C: Ord,
  P: NodePtr,
  A: Allocator,
{
  /// Returns the change slot of the deepest node reached by descending `key`: the
  /// node at `key`, or — when `key` is absent or ends mid-edge — the deepest
  /// existing node on its path. Because copy-on-write path-copies every ancestor of
  /// a change, listening on this slot fires on any change to `key` or anything
  /// beneath it.
  pub(crate) fn watch_slot<'k, K, I>(&self, key: I) -> &WatchSlot
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    let mut node = self;
    let mut key = key.peekable();
    loop {
      let Some(first) = key.peek() else {
        return &node.watch;
      };
      let Ok(i) = node.child_index_cmp::<K>(first.clone()) else {
        return &node.watch;
      };
      let edge = &node.children()[i];
      let label = edge.label.as_slice();
      let shared = match_prefix::<K, _>(label, &mut key);
      if shared == label.len() {
        node = &edge.child;
      } else {
        return &node.watch;
      }
    }
  }
}

/// Collects the change slot of every node in a subtree (a whole base subtree the
/// published version removed) into `out`. Pushes only; never fires (the caller fires
/// after the whole — fallible — walk, so notification is all-or-nothing).
///
/// Iterative (explicit `Vec` stack), so depth is heap-bounded, not call-stack-bounded
/// — a deep removed chain cannot overflow the stack during notification, matching the
/// crate's value/range iterators.
fn collect_subtree<'a, P, C, V, A>(node: &'a Link<P, C, V, A>, out: &mut Vec<&'a WatchSlot, A>)
where
  P: NodePtr + 'a,
  V: 'a,
  C: 'a,
  A: Allocator + Clone + 'a,
{
  let mut stack = collect_in([node], out.allocator().clone());
  while let Some(n) = stack.pop() {
    out.push(&n.watch);
    for edge in n.children() {
      stack.push(&edge.child);
    }
  }
}

/// A pending position in the changed-node diff, driven by an explicit work stack so
/// the walk's depth is heap-bounded (no recursion on trie node-depth). Each variant
/// borrows `'a` from the *base* tree, exactly as the collected `&'a WatchSlot`s do.
enum Work<'a, P, C, V, A>
where
  P: NodePtr,
  A: Allocator,
{
  /// A base node and the work node at the *same* key position, to diff.
  Pair(&'a Link<P, C, V, A>, &'a Link<P, C, V, A>),
  /// A base node that lands mid-edge in the work tree (merged away): `(base, suf, w)`
  /// where the work continues with `suf` to node `w`.
  MidEdge(&'a Link<P, C, V, A>, &'a [C], &'a Link<P, C, V, A>),
  /// A whole base subtree the published version removed.
  Subtree(&'a Link<P, C, V, A>),
}

/// Collects the change slot of every *base* node the published version replaced or
/// removed, found by a pointer-identity diff of `base` against `work` (the new tree).
/// `base` and `work` are the nodes at the *same* key position. Pointer-equal
/// subtrees are shared verbatim and pruned (never descended into); the walk visits
/// each replaced node and scans its direct children, so it scales with the changed
/// paths and their siblings — not the whole tree (so it is *not* `O(changed nodes)`
/// when a replaced node has high fanout). The
/// collected slots are BASE nodes, so they borrow `base`; the caller fires them only
/// after this (fallible) walk returns, keeping notification all-or-nothing.
///
/// Iterative (explicit `Work` stack): every position that would recurse instead
/// pushes a `Work` item, so a deep changed path is heap-bounded and cannot overflow
/// the call stack during notification.
pub(crate) fn collect_changed<'a, P, C, V, A>(
  base: &'a Link<P, C, V, A>,
  work: &'a Link<P, C, V, A>,
  out: &mut Vec<&'a WatchSlot, A>,
) where
  C: Ord + 'a,
  P: NodePtr + 'a,
  V: 'a,
  A: Allocator + Clone + 'a,
{
  let mut stack = collect_in(
    [Work::<P, C, V, A>::Pair(base, work)],
    out.allocator().clone(),
  );
  drive::<P, C, V, A>(&mut stack, out);
}

/// Drains a seeded `Work` stack, collecting every changed base node's slot into
/// `out`. The single owner of the diff's control flow: each match arm pushes follow-up
/// `Work` rather than recursing, so the only growth is the heap `stack`.
fn drive<'a, P, C, V, A>(stack: &mut Vec<Work<'a, P, C, V, A>, A>, out: &mut Vec<&'a WatchSlot, A>)
where
  C: Ord + 'a,
  P: NodePtr + 'a,
  V: 'a,
  A: Allocator + 'a,
{
  while let Some(item) = stack.pop() {
    match item {
      Work::Pair(base, work) => {
        if P::ptr_eq::<Node<P, C, V, A>, A>(base, work) {
          continue;
        }
        out.push(&base.watch);
        for be in base.children() {
          if let Some(next) = locate::<P, C, V, A>(work, &be.label, &be.child) {
            stack.push(next);
          }
        }
      }
      Work::MidEdge(base, suf, w) => {
        out.push(&base.watch);
        for be in base.children() {
          if let Some(next) = locate_edge::<P, C, V, A>(suf, w, &be.label, &be.child) {
            stack.push(next);
          }
        }
      }
      Work::Subtree(node) => {
        out.push(&node.watch);
        for edge in node.children() {
          stack.push(Work::Subtree(&edge.child));
        }
      }
    }
  }
}

/// Computes where base `child` (reached from its parent by `label`) sits under work
/// node `w`, returning the follow-up [`Work`] (or `None` when the position is shared
/// verbatim, i.e. nothing to collect). Handles edge *splits* (`label` spans several
/// shorter work edges) and *merges* (`label` ends mid-edge inside a longer work edge
/// — the base node there was merged away but its subtree may live on past the split
/// point). The internal `loop` walks work edges within the hop; it never recurses.
fn locate<'a, P, C, V, A>(
  w: &'a Link<P, C, V, A>,
  label: &'a [C],
  child: &'a Link<P, C, V, A>,
) -> Option<Work<'a, P, C, V, A>>
where
  C: Ord + 'a,
  P: NodePtr + 'a,
  V: 'a,
  A: Allocator + 'a,
{
  let mut cur = w;
  let mut rest = label;
  loop {
    if rest.is_empty() {
      // `child` sits exactly at `cur`.
      return (!P::ptr_eq::<Node<P, C, V, A>, A>(child, cur)).then_some(Work::Pair(child, cur));
    }
    let Ok(i) = cur.child_index(&rest[0]) else {
      return Some(Work::Subtree(child));
    };
    let edge = &cur.children()[i];
    let common = common_len(rest, &edge.label);
    if common == edge.label.len() {
      // Consumed the whole work edge; keep descending.
      rest = &rest[common..];
      cur = &edge.child;
    } else if common == rest.len() {
      // `rest` is a prefix of this longer work edge (a merge): `child` lands
      // mid-edge, so the node itself is gone; continue against the edge's suffix.
      return Some(Work::MidEdge(child, &edge.label[common..], &edge.child));
    } else {
      return Some(Work::Subtree(child));
    }
  }
}

/// Computes where base `child` (reached by `label`) sits against a virtual work edge
/// `suf` -> `w` — a position partway down a merged work edge — returning the follow-up
/// [`Work`]. Bounded by the edge-label lengths of a single hop; it never recurses.
fn locate_edge<'a, P, C, V, A>(
  suf: &'a [C],
  w: &'a Link<P, C, V, A>,
  label: &'a [C],
  child: &'a Link<P, C, V, A>,
) -> Option<Work<'a, P, C, V, A>>
where
  C: Ord + 'a,
  P: NodePtr + 'a,
  V: 'a,
  A: Allocator + 'a,
{
  let common = common_len(label, suf);
  if common == suf.len() {
    // `suf` consumed; the rest of `label` descends from `w`.
    locate::<P, C, V, A>(w, &label[common..], child)
  } else if common == label.len() {
    // `label` is a prefix of `suf`: `child` lands still further mid-edge.
    Some(Work::MidEdge(child, &suf[common..], w))
  } else {
    Some(Work::Subtree(child))
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  P: NodePtr,
  A: Allocator,
{
  /// Returns `true` if the physical root node is absent (the `None`-root state the
  /// `watch` empty-position slot keys off). Distinct from [`is_empty`](Root::is_empty):
  /// the root node can exist with `len == 0` only transiently mid-mutation, but
  /// `watch_slot` returns `None` exactly when this is `true`.
  #[inline]
  pub(crate) const fn root_is_none(&self) -> bool {
    self.root.is_none()
  }

  /// Canonicalizes a *logically* empty trie (`len == 0`) to the *physically* empty
  /// `None`-root state, so "empty ⟺ root is None" holds. A net-empty mutation (e.g.
  /// insert-then-remove the same key from an empty base) can leave `root = Some(empty
  /// node)` with `len == 0`; without this, the `watch` diff would read that as a
  /// None -> Some transition and spuriously wake empty-position watchers. Called by
  /// the `watch` `commit` before computing the per-epoch empty slot.
  #[inline]
  pub(crate) fn canonicalize_empty(&mut self) {
    if self.len == 0 {
      self.root = None;
    }
  }
}

impl<P, C, V, A> Root<P, C, V, A>
where
  C: Ord,
  P: NodePtr,
  A: Allocator,
{
  /// The change slot to listen on for `key`, or `None` only when the trie is empty
  /// (no root node exists; the caller supplies its own empty-position slot). See
  /// [`Node::watch_slot`].
  pub(crate) fn watch_slot<'k, K, I>(&self, key: I) -> Option<&WatchSlot>
  where
    K: RadixKey<Owned = C> + ?Sized + 'k,
    I: Iterator<Item = K::Component<'k>>,
  {
    self.root.as_ref().map(|root| root.watch_slot::<K, _>(key))
  }

  /// Collects the change slot of every node a newly published version replaced or
  /// removed (found by a pointer-identity diff) into `out`, WITHOUT firing — so the
  /// caller can fire all-or-nothing after this (fallible) walk returns. `self` is the
  /// newly published tree and `base` the version the producing transaction was opened
  /// from. Returns `true` iff the trie went from empty to non-empty, signalling the
  /// caller to fire its empty-position slot.
  ///
  /// The collected slots are BASE nodes, so they borrow `base` (alive for the call);
  /// the caller fires them after the walk. Call only after `self` is the live version
  /// (the public [`crate::sync::Radix::notify_changes_since`] enforces this);
  /// committing alone must not fire, so a lost-CAS tree is discarded without ever
  /// calling this. The walk runs user `C` comparisons (`child_index`/`common_len`),
  /// so a panicking `Ord`/`PartialEq` aborts it with `out` dropped — firing nothing
  /// for that transition, matching the crate's strong-exception-guarantee style.
  pub(crate) fn collect_changes<'a>(
    &'a self,
    base: &'a Self,
    out: &mut Vec<&'a WatchSlot, A>,
  ) -> bool
  where
    A: Clone,
  {
    match (base.root.as_ref(), self.root.as_ref()) {
      (None, None) => false,
      (None, Some(_)) => true,
      (Some(b), None) => {
        collect_subtree::<P, C, V, A>(b, out);
        false
      }
      (Some(b), Some(w)) => {
        if !P::ptr_eq::<Node<P, C, V, A>, A>(b, w) {
          collect_changed::<P, C, V, A>(b, w, out);
        }
        false
      }
    }
  }
}
