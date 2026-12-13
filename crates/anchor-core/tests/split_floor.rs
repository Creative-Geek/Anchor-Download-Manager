//! G8: the smallest slice follows the measured rate (ADR-0079).
//!
//! Read the rate estimator at every split decision: above 116,800 B/s the smallest slice is
//! 116,800 bytes, otherwise 11,680. The field is zero until the estimator
//! has run, so a fresh pass starts on the small floor and can still fill its connection budget on
//! a small file or a slow server.

mod common;

use anchor_core::{DownloadRequest, Engine};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 42;

/// The audit's own example: a 500 KiB file holds at most four slices under the 116,800-byte
/// floor (2 x the floor is the least a slice may keep), so the ramp stops at three children.
/// Under the rate-derived 11,680 floor the same file fills an eight-connection budget.
///
/// The server is slowed so the first slices are still streaming when the splitter looks at them:
/// at full speed a 116,800-byte slice is finished before the next scheduler tick, and no
/// splitter can split a slice that is already done (ADR-0082).
#[tokio::test]
async fn a_small_file_fills_the_connection_budget_on_the_small_floor() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 500 * KIB;
    let res = srv
        .file("small.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(64 * KIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = common::config();
    cfg.max_conns = 8;
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("small.bin"))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // Children are the ranged requests that served bytes; the initial probe is not ranged and
    // is filtered out, so this counts the slices the splitter actually opened.
    let children = res
        .stats()
        .requests()
        .iter()
        .filter(|r| r.range.is_some() && r.bytes_served > 0)
        .count();
    assert!(
        children >= 6,
        "the 11,680-byte floor must let a 500 KiB file fill the budget; \
         saw {children} child requests, which is the 116,800-byte floor's four slices"
    );
}
