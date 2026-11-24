//! The frame's header and the markers of the feed, and what a frame of another plugin's ring is to a reader.
#![allow(clippy::unwrap_used)]

mod common;

use common::{PLUGIN, Toy, commit, record};
use rise_feed::{
    ReadError, Reader, Writer,
    frame::{EncodeError, Frame, MAX_FRAME, Refused, decode, encode},
};
use rise_plugin::At;

fn bytes_of(frame: &Frame<Toy>, plugin: u8) -> Vec<u8> {
    let mut out = Box::new([0u8; MAX_FRAME]);
    let n = encode(frame, plugin, &mut out).unwrap();
    out[..n].to_vec()
}

/// A reader opened for one plugin does not read the frames of another's ring as its own: the plugin id is in
/// the header of every frame, and an id the reader was not opened for is refused as unsupported, never parsed.
#[test]
fn a_frame_of_an_unknown_plugin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let mut writer = Writer::create(&path, 1 << 20, PLUGIN).unwrap();
    writer.push(&commit(1));
    writer.push(&record(9, 2));
    // The ring of another plugin: the reader opened for the first plugin (0) refuses its first frame, and
    // keeps refusing it.
    let mut other = Reader::open(&path, 0).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            other.next::<Toy>(&mut Vec::new()),
            Err(ReadError::Unsupported)
        ));
    }
    // The frame by itself says the same.
    let bytes = bytes_of(&commit(1), PLUGIN);
    assert_eq!(decode::<Toy>(&bytes, 0), Err(Refused::Plugin));
    assert_eq!(decode::<Toy>(&bytes, PLUGIN), Ok(commit(1)));
    // And the reader opened for the right plugin reads both.
    let mut right = Reader::open(&path, PLUGIN).unwrap();
    let mut scratch = Vec::new();
    assert_eq!(right.next::<Toy>(&mut scratch).unwrap(), Some(commit(1)));
    assert_eq!(right.next::<Toy>(&mut scratch).unwrap(), Some(record(9, 2)));
}

/// Where the header says zero, a reader never reads a frame that has something else.
#[test]
fn the_two_bytes_after_the_plugin_id_are_zero() {
    let good = bytes_of(&commit(5), PLUGIN);
    for at in [6, 7] {
        let mut bad = good.clone();
        bad[at] = 1;
        assert_eq!(decode::<Toy>(&bad, PLUGIN), Err(Refused::Malformed));
    }
}

#[test]
fn a_record_whose_kind_is_a_marker_or_the_filler_is_not_written() {
    struct Bad(u8);
    impl rise_plugin::Codec for Bad {
        const MAX_BYTES: usize = 8;
        fn kind(&self) -> u8 {
            self.0
        }
        fn encode(&self, _: &mut [u8]) -> Result<usize, rise_plugin::TooLarge> {
            Ok(0)
        }
        fn decode(kind: u8, _: &[u8]) -> Result<Self, rise_plugin::Malformed> {
            Ok(Self(kind))
        }
    }
    let mut out = Box::new([0u8; MAX_FRAME]);
    for kind in [0, 3, 4, 5, 6, 7] {
        assert_eq!(
            encode(&Frame::Record(Bad(kind)), 0, &mut out),
            Err(EncodeError::Kind),
            "kind {kind}"
        );
    }
    assert!(encode(&Frame::Record(Bad(8)), 0, &mut out).is_ok());
}

#[test]
fn a_marker_has_its_header_and_its_padding_and_nothing_else() {
    let at = At { block: 9, tx: 2 };
    for (frame, words) in [
        (Frame::<Toy>::Settled, 1),
        (Frame::Reset, 1),
        (Frame::Lost, 1),
        (Frame::Suspect(at), 3),
        (commit(3), 4),
    ] {
        let bytes = bytes_of(&frame, PLUGIN);
        assert_eq!(bytes.len(), words * 8, "{frame:?}");
        assert_eq!(bytes[5], PLUGIN);
        assert_eq!(decode::<Toy>(&bytes, PLUGIN), Ok(frame));
        // Non-zero padding or a length that is not the frame's: refused.
        let mut long = bytes.clone();
        long.extend([0; 8]);
        assert!(decode::<Toy>(&long, PLUGIN).is_err());
    }
}
