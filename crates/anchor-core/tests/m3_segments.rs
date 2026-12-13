//! M3 Segment table property tests (plan 9.6, invariant I3).
//!
//! Random sequences of splits and advances must preserve invariant I3 (exact partition of [0, total_len)
//! with no gaps and no overlaps, done <= len), and conserve total downloaded progress.

use anchor_core::segments::SegmentTable;
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum TableOp {
    Split { seg_idx: usize, min_size: u64 },
    Advance { seg_idx: usize, bytes: u64 },
}

fn arb_op() -> impl Strategy<Value = TableOp> {
    prop_oneof![
        (0..16usize, 1u64..1024)
            .prop_map(|(seg_idx, min_size)| TableOp::Split { seg_idx, min_size }),
        (0..16usize, 1u64..4096).prop_map(|(seg_idx, bytes)| TableOp::Advance { seg_idx, bytes }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn invariant_i3_partition_holds_under_arbitrary_operations(
        total_len in 1u64..50_000,
        ops in proptest::collection::vec(arb_op(), 0..50),
    ) {
        let mut table = SegmentTable::new(total_len);
        prop_assert!(table.check_invariants().is_ok());

        let mut expected_done = 0u64;

        for op in ops {
            match op {
                TableOp::Split { seg_idx, min_size } => {
                    let _ = table.split(seg_idx, min_size);
                }
                TableOp::Advance { seg_idx, bytes } => {
                    if seg_idx < table.segments().len() {
                        let remaining = table.segments()[seg_idx].remaining();
                        let take = bytes.min(remaining);
                        if take > 0 {
                            prop_assert!(table.advance(seg_idx, take).is_ok());
                            expected_done += take;
                        }
                    }
                }
            }
            prop_assert!(table.check_invariants().is_ok());
            prop_assert_eq!(table.total_done(), expected_done);
        }

        prop_assert_eq!(table.total_len(), total_len);
        prop_assert!(table.total_done() <= total_len);
    }

    #[test]
    fn split_preserves_total_partition_and_written_bytes(
        total_len in 2u64..100_000,
        advance_bytes in 0u64..50_000,
    ) {
        let mut table = SegmentTable::new(total_len);
        let take = advance_bytes.min(total_len);
        if take > 0 {
            prop_assert!(table.advance(0, take).is_ok());
        }

        let pre_done = table.total_done();
        let _ = table.split(0, 1);

        prop_assert!(table.check_invariants().is_ok());
        prop_assert_eq!(table.total_done(), pre_done);
        prop_assert_eq!(table.total_len(), total_len);
    }
}
