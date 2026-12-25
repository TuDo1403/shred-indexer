//! The risk plugin's ring written as the host's frame sink, and read back.
#![allow(clippy::unwrap_used)]

use rise_feed::{Mirror, ReadError, Writer};
use rise_plugin::{At, Effects, Frame, Tap, Worker};
use risex_risk::Leg;
use risex_risk::{RING_ID, RiskItem, RiskRecord, RiskWorker, mirror_worker};
use risex_state::position::MarginMode;
use risex_views::Unknown;

/// A record of more legs than a frame takes goes through the feed: the run goes on (the worker got it and
/// the commit), the feed counts it lost, and a mirror stops at the marker instead of missing the account.
#[test]
fn a_record_of_300_legs_is_lost_to_the_feed_and_not_to_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let mut feed = Writer::create(&path, 1 << 20, RING_ID).unwrap();
    let mut mirror = Mirror::open(&path, RING_ID, mirror_worker(true)).unwrap();
    let mut worker = RiskWorker::new(0, false);
    let mut fx = Effects::default();
    let record = RiskRecord {
        user: 9,
        address: Default::default(),
        active: true,
        stored: None,
        margin_scale: 0,
        legs: vec![
            Leg {
                market: 1,
                margin_mode: MarginMode::Cross,
                input: Err(Unknown::NoBook),
            };
            300
        ],
    };
    let at = At { block: 1, tx: 1 };
    for frame in [Frame::Record(RiskItem::Record(record)), Frame::Commit(at)] {
        Tap::<RiskItem>::frame(&mut feed, &frame);
        worker.on(frame, &mut fx);
    }
    let written = Tap::<RiskItem>::written(&feed);
    assert_eq!((written.frames, written.lost), (2, 1));
    assert!(
        worker.shard().record(9).is_some(),
        "the run routed it all the same"
    );
    assert!(matches!(mirror.step(), Err(ReadError::Lost)));
    assert!(
        matches!(mirror.step(), Err(ReadError::Lost)),
        "and stays stopped"
    );
}
