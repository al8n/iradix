//! A list of edits on the trie, and on the same trie over nodes of safe code. After each
//! edit all nodes, labels, values and counts must be the same.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| iradix::side_by_side::run(data));
