//! The loop's verdicts, read from the figures of its reports.

use serde::Serialize;

use super::{FollowReport, STREAM_LOST_AFTER};
use crate::{glue::Sound, options::RunReport};

/// A dapp's report with nothing wrong in it.
#[derive(Debug, Default, Serialize)]
struct Clean;

impl Sound for Clean {
    fn sound(&self) -> bool {
        true
    }
}

/// `follow` and `run` read the stream by one rule: the same figures give the same answer in both reports.
#[test]
fn follow_and_run_agree_on_whether_the_stream_held() {
    // (sealed from shreds, receipts after the first of them, receipts since the last of them, held)
    let cases = [
        (0, 0, 0, false),
        (10, 0, 0, true),
        (10, 10, 0, true),
        (10, 11, 0, false),
        (10, 0, STREAM_LOST_AFTER - 1, true),
        (10, 0, STREAM_LOST_AFTER, false),
    ];
    for (shreds, after, since, held) in cases {
        let followed = FollowReport {
            digests_equal: true,
            stats: rise_order::Stats {
                seals_from_shreds: shreds,
                ..Default::default()
            },
            receipts_after_catch_up: after,
            receipts_since_shreds: since,
            ..Default::default()
        };
        // Catch-up took 5 blocks, when a block sealed from shreds at all.
        let ran = RunReport::<Clean> {
            catch_up_blocks: (shreds != 0).then_some(5),
            blocks: 5 + shreds + after,
            states_equal: true,
            receipts_after_catch_up: after,
            receipts_since_shreds: since,
            ..Default::default()
        };
        let case = (shreds, after, since);
        assert_eq!((case, followed.ok()), (case, held));
        assert_eq!((case, ran.ok()), (case, held));
    }
}
