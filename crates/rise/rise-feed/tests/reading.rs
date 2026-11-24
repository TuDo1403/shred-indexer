//! What a mirror is reading: one function takes it from one reading to the next.

use rise_feed::{Event as E, Reading as R};

#[test]
fn a_reading_changes_by_one_function_over_every_pair() {
    for (from, event, to) in [
        (R::Attached, E::Frame, R::Following),
        (R::Following, E::Frame, R::Following),
        (R::Lapped, E::Frame, R::Lapped),
        (R::Rejoining, E::Frame, R::Rejoining),
        (R::Attached, E::Lapped, R::Lapped),
        (R::Following, E::Lapped, R::Lapped),
        (R::Lapped, E::Lapped, R::Lapped),
        (R::Rejoining, E::Lapped, R::Rejoining),
        (R::Attached, E::Rejoin, R::Rejoining),
        (R::Following, E::Rejoin, R::Rejoining),
        (R::Lapped, E::Rejoin, R::Rejoining),
        (R::Rejoining, E::Rejoin, R::Rejoining),
        (R::Rejoining, E::Rejoined(true), R::Attached),
        (R::Rejoining, E::Rejoined(false), R::Lapped),
        (R::Attached, E::Rejoined(true), R::Attached),
        (R::Following, E::Rejoined(false), R::Following),
        (R::Lapped, E::Rejoined(true), R::Lapped),
    ] {
        assert_eq!(from.on(event), to, "{from:?} on {event:?}");
    }
}
