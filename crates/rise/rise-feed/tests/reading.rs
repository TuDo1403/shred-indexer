//! What a mirror is reading: one function takes it from one state to the next.

use rise_feed::{Event as E, Reading as R};

#[test]
fn a_reading_changes_by_one_function_over_every_pair() {
    let lap = E::Lapped { at: 3, written: 9 };
    let lapped = R::Lapped { at: 3, written: 9 };
    let elsewhere = R::Lapped { at: 1, written: 2 };
    for (from, event, to) in [
        (R::Attached, E::Frame, R::Following),
        (R::Following, E::Frame, R::Following),
        (lapped, E::Frame, lapped),
        (R::Attached, lap, lapped),
        (R::Following, lap, lapped),
        (elsewhere, lap, lapped),
        (R::Attached, E::Rejoined, R::Attached),
        (R::Following, E::Rejoined, R::Attached),
        (lapped, E::Rejoined, R::Attached),
    ] {
        assert_eq!(from.on(event), to, "{from:?} on {event:?}");
    }
}
