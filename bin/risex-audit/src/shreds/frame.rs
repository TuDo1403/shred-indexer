//! What a line of a recording is, decided once for the recorder and for `check`.

use rise_source::shred::{Frame, ShredRaw};

/// A line of a recording.
#[derive(Debug)]
pub(super) enum Line<'a> {
    /// A shred, read as the live stream reads it.
    Shred(ShredRaw<'a>),
    /// JSON that holds no shred: an `error` frame, or one with no `params.result` (the subscription's answer).
    Skip,
    /// Not JSON.
    NotJson,
    /// JSON with a `params.result` that does not read as a shred: the error says why.
    Unreadable(serde_json::Error),
}

/// Classifies `line`. A shred is one parse; the second parse that tells the other kinds apart is made only for a
/// line that did not read as one.
pub(super) fn classify(line: &str) -> Line<'_> {
    match serde_json::from_str::<Frame<ShredRaw<'_>>>(line) {
        Ok(frame) if !frame.error => Line::Shred(frame.params.result),
        Ok(_) => Line::Skip,
        Err(error) => match serde_json::from_str::<serde_json::Value>(line) {
            Err(_) => Line::NotJson,
            Ok(value) if value.pointer("/params/result").is_none() => Line::Skip,
            Ok(_) => Line::Unreadable(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each kind of line is told from the others.
    #[test]
    fn a_line_is_one_of_four_kinds() {
        let shred = r#"{"params":{"result":{"blockNumber":7,"blockTimestamp":5,"shredIdx":3}}}"#;
        assert!(
            matches!(classify(shred), Line::Shred(s) if (s.block_number, s.shred_idx) == (7, 3))
        );
        let error = r#"{"error":null,"params":{"result":{"blockNumber":7,"blockTimestamp":5,"shredIdx":3}}}"#;
        assert!(matches!(classify(error), Line::Skip));
        assert!(matches!(classify(r#"{"id":1,"result":"0x1"}"#), Line::Skip));
        assert!(matches!(classify("{\"params\":"), Line::NotJson));
        // A quantity may be a `0x` string.
        let hex = r#"{"params":{"result":{"blockNumber":"0x10","blockTimestamp":"0x5","shredIdx":"0x2"}}}"#;
        assert!(
            matches!(classify(hex), Line::Shred(s) if (s.block_number, s.shred_idx) == (16, 2))
        );
        // No timestamp: the stream would not read it.
        let unreadable = r#"{"params":{"result":{"blockNumber":7,"shredIdx":3}}}"#;
        assert!(matches!(classify(unreadable), Line::Unreadable(_)));
    }
}
