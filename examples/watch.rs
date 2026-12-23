//! Waiting for a change, with `sync::Radix` and the standard library alone.
//!
//! A version never changes. So what somebody waits for does not happen in a trie, but
//! where versions are published, and that place is yours. This shows two of them:
//!
//! - **A few waiters.** Everybody wakes at each version and asks `shares_prefix` whether
//!   it changes what they wait for. The question takes two lookups.
//! - **Many waiters.** Everybody leaves a mark at the prefix that they wait for, and the
//!   writer asks `for_each_changed` whom to wake. That takes time for what was written,
//!   and not for the number of those who wait.
//!
//! Async code has the `Notify` or the channel of its runtime in the place of the
//! condition variable and of the channels here. The questions are the same.
//!
//! Run with: `cargo run --example watch`

use std::{
  sync::{
    Condvar, Mutex,
    mpsc::{Receiver, Sender, channel},
  },
  thread,
};

use iradix::{Utf8, sync::Radix};

type Version = Radix<Utf8, u64>;

fn main() {
  a_few_waiters();
  many_waiters();
  println!("\nwatch example: ok");
}

/// The newest version, and a bell that rings for each one.
#[derive(Default)]
struct Store {
  newest: Mutex<Version>,
  published: Condvar,
}

impl Store {
  /// The newest version. A clone of a trie takes the same short time for any size.
  fn load(&self) -> Version {
    self.newest.lock().unwrap().clone()
  }

  /// Makes one new version with these edits, and wakes everybody.
  fn publish(&self, edit: impl FnOnce(&mut Version)) {
    edit(&mut self.newest.lock().unwrap());
    self.published.notify_all();
  }

  /// Waits until something at `prefix` or below is not as it was in `seen`, and gives back
  /// the version in which it is not.
  ///
  /// No change gets lost between `load` and this. It does not ask whether the bell rings
  /// from now on, but whether the newest version is still like the one that was seen.
  fn wait_for_change(&self, seen: &Version, prefix: &str) -> Version {
    let newest = self.newest.lock().unwrap();
    let is_same = |newest: &mut Version| newest.shares_prefix(seen, prefix);
    self.published.wait_while(newest, is_same).unwrap().clone()
  }
}

fn a_few_waiters() {
  let store = Store::default();
  store.publish(|trie| {
    trie.insert("config/port", 80);
  });
  let seen = store.load();

  thread::scope(|s| {
    let waiter = s.spawn(|| store.wait_for_change(&seen, "config/"));
    // This may wake the waiter, but nothing below "config/" is new.
    store.publish(|trie| {
      trie.insert("jobs/1", 1);
    });
    store.publish(|trie| {
      trie.insert("config/port", 8080);
    });
    let changed = waiter.join().unwrap();
    assert_eq!(changed.get("config/port"), Some(&8080));
  });

  // Who comes after the change does not wait at all.
  let changed = store.wait_for_change(&seen, "config/");
  assert_eq!(changed.get("config/port"), Some(&8080));
  // What was seen stays as it is.
  assert_eq!(seen.get("config/port"), Some(&80));
  println!("a waiter slept through a new job and woke for a new port");
}

/// The newest version, and the channels of those who wait, each at their prefix.
#[derive(Default)]
struct Hub(Mutex<State>);

#[derive(Default)]
struct State {
  newest: Version,
  waiting: Radix<Utf8, Vec<Sender<Version>>>,
}

impl Hub {
  /// The newest version, and a channel for every later one in which something at `prefix`
  /// or below is not as it was in the version before.
  fn subscribe(&self, prefix: &str) -> (Version, Receiver<Version>) {
    let (sender, receiver) = channel();
    let mut state = self.0.lock().unwrap();
    state.waiting.upsert_with(prefix, |senders| {
      let mut senders = senders.unwrap_or_default();
      senders.push(sender);
      Some(senders)
    });
    (state.newest.clone(), receiver)
  }

  /// Makes one new version with these edits, and sends it to those whom it concerns.
  fn publish(&self, edit: impl FnOnce(&mut Version)) {
    let mut state = self.0.lock().unwrap();
    let before = state.newest.clone();
    edit(&mut state.newest);
    let State { newest, waiting } = &*state;
    newest.for_each_changed(&before, waiting, |senders| {
      for sender in senders {
        // This fails for somebody who has gone. A program that runs for long takes such
        // a mark away.
        let _ = sender.send(newest.clone());
      }
    });
  }
}

fn many_waiters() {
  let hub = Hub::default();
  let (_, everybody) = hub.subscribe("users/");
  let users: Vec<_> = (0..1000)
    .map(|i| hub.subscribe(&format!("users/{i}/")).1)
    .collect();

  hub.publish(|trie| {
    trie.insert("users/7/name", 1);
  });
  hub.publish(|trie| {
    trie.insert("jobs/1", 1);
  });

  let called: Vec<usize> = (0..users.len())
    .filter(|i| users[*i].try_iter().count() > 0)
    .collect();
  assert_eq!(called, [7]);
  assert_eq!(everybody.try_iter().count(), 1);
  println!(
    "one of {} waiters was called, and the one for all users",
    users.len()
  );
}
