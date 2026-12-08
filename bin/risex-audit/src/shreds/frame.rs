//! What a line of a recording is, decided once for the recorder and for `check`: both read the lines of a text
//! through [`classified_lines`].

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

/// The lines of `text` as a recording file holds them (`str::lines`), each classified. `check` reads the file through
/// it and the recorder reads the bytes it is about to write, so that the two read one file one way. Whether a last
/// line with no newline was cut short is the caller's to decide: this gives it as any other.
pub(super) fn classified_lines(text: &str) -> impl DoubleEndedIterator<Item = Line<'_>> {
    text.lines().map(classify)
}

/// Classifies `line`. A shred is one parse; the second parse that tells the other kinds apart is made only for a
/// line that did not read as one.
fn classify(line: &str) -> Line<'_> {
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
#[allow(clippy::unwrap_used)]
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

    /// The kinds of the lines of `text`, as the file holds them, in a word each.
    fn kinds(text: &str) -> Vec<&'static str> {
        classified_lines(text)
            .map(|line| match line {
                Line::Shred(_) => "shred",
                Line::Skip => "skip",
                Line::NotJson => "not json",
                Line::Unreadable(_) => "unreadable",
            })
            .collect()
    }

    const SHRED: &str =
        r#"{"params":{"result":{"blockNumber":7,"blockTimestamp":5,"shredIdx":3}}}"#;

    /// What the recorder writes for a frame is the frame and a newline, and what `check` reads is the file: the lines
    /// of each kind of frame, as one function gives them to both.
    #[test]
    fn a_frame_and_its_newline_is_the_lines_a_recording_holds() {
        let written = |frame: &str| kinds(&format!("{frame}\n"));
        assert_eq!(written(SHRED), ["shred"]);
        assert_eq!(written(r#"{"error":null,"params":{}}"#), ["skip"]);
        assert_eq!(written(r#"{"id":1,"result":"0x1"}"#), ["skip"]);
        assert_eq!(written("ping"), ["not json"]);
        let unreadable = r#"{"params":{"result":{"blockNumber":7,"shredIdx":3}}}"#;
        assert_eq!(written(unreadable), ["unreadable"]);
        // A frame that ends with a newline is followed by the blank line the recorder's own newline makes.
        assert_eq!(written(&format!("{SHRED}\n")), ["shred", "not json"]);
        assert_eq!(written(&format!("{SHRED}\r\n")), ["shred", "not json"]);
        // An empty frame is a blank line.
        assert_eq!(written(""), ["not json"]);
        // JSON allows a newline between tokens: each piece is a line, and neither is a shred.
        let (head, tail) = SHRED.split_at(SHRED.find("\"result\"").unwrap());
        assert_eq!(
            written(&format!("{head}\n{tail}")),
            ["not json", "not json"]
        );
        assert_eq!(
            written(&format!("{head}\r\n{tail}")),
            ["not json", "not json"]
        );
        // A shred after a line that is not JSON is still read, as `check` reads it.
        assert_eq!(written(&format!("junk\n{SHRED}")), ["not json", "shred"]);
    }

    /// A text that does not end with a newline has its last line all the same (the caller decides whether it was cut
    /// short), and the lines come from the end as well as from the start.
    #[test]
    fn the_lines_are_read_from_either_end() {
        let text = format!("{SHRED}\nping");
        assert_eq!(kinds(&text), ["shred", "not json"]);
        assert!(matches!(
            classified_lines(&text).next_back(),
            Some(Line::NotJson)
        ));
        assert!(kinds("").is_empty());
    }
}
