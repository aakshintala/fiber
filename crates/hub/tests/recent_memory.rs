//! What reading a large `recent.jsonl` costs in memory. This binary installs
//! `fakes::alloc::Counting` and holds nothing else.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code, helpers included"
)]

use std::fmt::Write;

use fakes::alloc::{Counting, bytes_during};
use hub::RecentIndex;

#[global_allocator]
static ALLOC: Counting = Counting;

const MIB: usize = 1 << 20;

/// One row of the shape older builds wrote: a whole first prompt in both
/// names.
fn row(n: usize, name: &str) -> String {
    format!(
        r#"{{"session_id":"s_{n:016x}","ts":{n},"project":"p","workspace":"/w","name":"{name}","how":"exited","status":{{"name":"{name}","workspace":"/w","project":"p","model":"m/x","state":"idle","since":1,"started":1,"calls":0,"spend":{{"tokens":{{"input":0,"cache_read":0,"cache_write":{{}},"output":0}},"cost":0,"subscription_cost":0}},"delegates":0,"jobs":0,"clients":0}}}}"#
    )
}

#[test]
fn a_large_index_is_never_held_whole_and_is_read_once() {
    let home = fakes::TempDir::new("hm");
    let name = "word ".repeat(2_000);
    let mut text = String::new();
    for n in 0..1_000 {
        writeln!(text, "{}", row(n, &name)).unwrap();
    }
    assert!(text.len() > 19 * MIB);
    std::fs::write(home.path().join("recent.jsonl"), text).unwrap();

    let index = RecentIndex::new(home.path());
    let (rows, first) = bytes_during(|| index.rows());
    assert_eq!(rows.len(), 1_000);
    assert!(first.peak() < 4 * MIB, "first read held {}", first.peak());
    drop(rows);

    // A second request reads nothing: it copies the short rows.
    let (rows, again) = bytes_during(|| index.rows());
    assert_eq!(rows.len(), 1_000);
    assert!(again.peak() < 2 * MIB, "second read held {}", again.peak());
}
