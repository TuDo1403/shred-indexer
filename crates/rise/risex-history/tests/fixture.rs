//! The replay fixture in git (`fixtures/replay`, 100 recorded mainnet blocks and the state before them)
//! replays to the state it was recorded with. A reducer change that alters results fails here.
#![allow(missing_docs, clippy::unwrap_used)]

use std::path::Path;

use risex_history::History;

#[test]
fn the_fixture_replays_to_its_recorded_end_state() {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/replay"
    ));
    let end = History::open(dir)
        .unwrap()
        .state_at(26_946_952, None)
        .unwrap();
    assert_eq!(end.from, 26_946_852, "replayed from the anchor");
    // The recorded state is compared as a state: a snapshot's bytes follow the order of its hash maps, so
    // two encodings of one state differ and a hash of them would pin nothing.
    let recorded = zstd::decode_all(&std::fs::read(dir.join("end.snap.zst")).unwrap()[..]).unwrap();
    let (header, recorded) = risex_store::decode::<risex_state::state::State>(
        &recorded,
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(header.block, end.block);
    assert!(
        end.state == recorded,
        "the end state of fixtures/replay changed (see its README)"
    );
}
