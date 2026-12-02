use std::{
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

use eyre::WrapErr;
use futures_util::{SinkExt, StreamExt};
use rise_source::shred::{Frame, SUBSCRIBE, ShredRaw};
use serde::Serialize;
use tokio_tungstenite::tungstenite::Message;

use super::FRAMES;

/// A connection that sends no text frame for this long ends the recording.
const SILENCE: Duration = Duration::from_secs(10);

/// How a recording ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    /// `--seconds` passed.
    Seconds,
    /// The stream closed first.
    Closed,
    /// The connection failed first: a peer gone without a close, which the line on stderr names.
    Dropped,
    /// No text frame arrived for `SILENCE`, first. A ping, pong or binary message is not one.
    Silent,
}

/// Arguments of `shreds record`.
#[derive(Debug, clap::Args)]
pub struct RecordArgs {
    /// The shred stream, as the indexer's `--ws`.
    #[arg(long)]
    pub ws: url::Url,
    /// How long to record; at least 1.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub seconds: u64,
    /// Directory the frames are written to (`frames.jsonl`).
    #[arg(long)]
    pub out: PathBuf,
}

/// What `record` wrote.
#[derive(Debug, Serialize)]
pub struct RecordReport {
    /// Text frames written, the subscribe acknowledgement included.
    pub frames: u64,
    /// Bytes of those frames.
    pub bytes: u64,
    /// Whole seconds the recording lasted.
    pub seconds: u64,
    /// How it ended. Only `seconds` is a recording of what was asked for.
    pub ended: Ended,
    /// The block of the first shred numbered 0 that was recorded. The block is whole only if the recording went on
    /// past it: an early end, or a `--seconds` shorter than a block, cuts it. A snapshot of the block before it
    /// is the start of `check`.
    pub first_whole_block: Option<u64>,
    /// The last `(block, shred)` seen.
    pub last: Option<(u64, u32)>,
}

impl RecordReport {
    /// Whether the command exits non-zero: the recording ended before `--seconds`.
    pub fn failed(&self) -> bool {
        self.ended != Ended::Seconds
    }
}

/// `(block, shred index)` of a shred frame, `None` for any other frame. The frame is read as the stream and `check`
/// read it. A frame that does not read as a shred is written all the same, with no position: `check` then counts
/// it as unparsed if it is not JSON, and refuses the recording if it is JSON with a `params.result`.
fn position(frame: &str) -> Option<(u64, u32)> {
    let frame = serde_json::from_str::<Frame<ShredRaw<'_>>>(frame).ok()?;
    let shred = frame.params.result;
    (!frame.error).then_some((shred.block_number, shred.shred_idx))
}

/// Runs `shreds record`.
pub async fn record(args: RecordArgs) -> eyre::Result<RecordReport> {
    record_until(args, SILENCE).await
}

/// `record` with the silence that ends a recording given, for a test that cannot wait [`SILENCE`].
async fn record_until(args: RecordArgs, silence: Duration) -> eyre::Result<RecordReport> {
    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    let path = args.out.join(FRAMES);
    let mut file = std::io::BufWriter::new(
        std::fs::File::create(&path).wrap_err_with(|| format!("creating {}", path.display()))?,
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(args.ws.as_str())
        .await
        .wrap_err("connecting to the shred stream")?;
    ws.send(Message::text(SUBSCRIBE)).await?;
    let mut report = RecordReport {
        frames: 0,
        bytes: 0,
        seconds: 0,
        ended: Ended::Seconds,
        first_whole_block: None,
        last: None,
    };
    // Why it ended before `--seconds`, for the line on stderr.
    let mut early = None;
    let start = Instant::now();
    let end = start + Duration::from_secs(args.seconds);
    // Only a text frame is life, as the stream decides it: a peer whose subscription died can still ping, and
    // `tungstenite` answers the ping itself.
    let mut last_text = start;
    while Instant::now() < end {
        // A wait does not run past `end`: a stream that is quiet at the very end has recorded what was asked.
        let silent_at = last_text + silence;
        let wait = end.min(silent_at).saturating_duration_since(Instant::now());
        let msg = match tokio::time::timeout(wait, ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Ok(Some(Err(error))) => {
                report.ended = Ended::Dropped;
                early = Some(format!("the connection failed: {error}"));
                break;
            }
            Ok(None) => {
                report.ended = Ended::Closed;
                early = Some("the stream closed".to_owned());
                break;
            }
            Err(_) => {
                if silent_at <= end {
                    report.ended = Ended::Silent;
                    early = Some(format!("no text frame for {} s", silence.as_secs_f64()));
                }
                break;
            }
        };
        let Message::Text(text) = msg else { continue };
        last_text = Instant::now();
        if let Some(at) = position(&text) {
            if at.1 == 0 && report.first_whole_block.is_none() {
                report.first_whole_block = Some(at.0);
            }
            report.last = Some(at);
        }
        writeln!(file, "{text}")?;
        report.frames += 1;
        report.bytes += text.len() as u64;
    }
    file.flush()?;
    report.seconds = start.elapsed().as_secs();
    if let Some(why) = early {
        eprintln!(
            "shreds record: ended after {} s of {} s: {why}",
            report.seconds, args.seconds
        );
    }
    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{net::TcpListener, thread};

    use super::*;

    /// A connection that sends nothing for the silence ends the recording as silent, long before `--seconds`. The
    /// process-level test cannot wait the 10 s of `SILENCE`; this one gives the recording a silence of 200 ms.
    #[tokio::test]
    async fn a_silent_stream_ends_the_recording_as_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = format!("ws://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let mut ws =
                tokio_tungstenite::tungstenite::accept(listener.accept().unwrap().0).unwrap();
            while ws.read().is_ok() {}
        });
        let out = tempfile::tempdir().unwrap();
        let args = RecordArgs {
            ws: ws.parse().unwrap(),
            seconds: 60,
            out: out.path().to_path_buf(),
        };
        let report = record_until(args, Duration::from_millis(200))
            .await
            .unwrap();
        assert_eq!(report.ended, Ended::Silent, "{report:?}");
        assert!(report.failed() && report.seconds < 5, "{report:?}");
        server.join().unwrap();
    }

    /// The help says how long a silence ends the recording, and the figure is `SILENCE`'s: the constant stays its
    /// one owner.
    #[test]
    fn the_help_gives_the_silence_the_recorder_keeps() {
        use clap::Subcommand;
        let commands =
            crate::shreds::ShredsCommand::augment_subcommands(clap::Command::new("shreds"));
        let help = commands
            .find_subcommand("record")
            .unwrap()
            .clone()
            .render_long_help()
            .to_string();
        assert!(help.contains(&format!("{} s", SILENCE.as_secs())), "{help}");
    }

    /// A frame has the position the stream and `check` read from it: a number or a `0x` quantity, and no other frame.
    #[test]
    fn a_frame_has_the_position_the_stream_reads() {
        let shred = |at: &str, extra: &str| format!(r#"{{{extra}"params":{{"result":{{{at}}}}}}}"#);
        let whole = r#""blockNumber":7,"blockTimestamp":5,"shredIdx":0"#;
        assert_eq!(position(&shred(whole, "")), Some((7, 0)));
        let hex = r#""blockNumber":"0x10","blockTimestamp":"0x5","shredIdx":"0x2""#;
        assert_eq!(position(&shred(hex, "")), Some((16, 2)));
        // No timestamp, an `error` member, and a frame that is no shred.
        assert_eq!(
            position(&shred(r#""blockNumber":7,"shredIdx":0"#, "")),
            None
        );
        assert_eq!(position(&shred(whole, r#""error":null,"#)), None);
        assert_eq!(position(r#"{"id":1,"result":"0x1"}"#), None);
    }

    /// A peer whose subscription died can still ping: only a text frame is life, as the stream decides it
    /// (`rise_source::shred`), so a peer that only pings ends the recording as silent, not at `--seconds`.
    #[tokio::test]
    async fn pings_do_not_keep_a_silent_stream_alive() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = format!("ws://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let mut ws =
                tokio_tungstenite::tungstenite::accept(listener.accept().unwrap().0).unwrap();
            // Ends when the recorder is gone, or after 5 s of pings if it never is.
            for _ in 0..100 {
                if ws.send(Message::Ping(Default::default())).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let out = tempfile::tempdir().unwrap();
        let args = RecordArgs {
            ws: ws.parse().unwrap(),
            seconds: 2,
            out: out.path().to_path_buf(),
        };
        let report = record_until(args, Duration::from_millis(200))
            .await
            .unwrap();
        assert_eq!(report.ended, Ended::Silent, "{report:?}");
        assert_eq!(report.frames, 0, "{report:?}");
        server.join().unwrap();
    }
}
