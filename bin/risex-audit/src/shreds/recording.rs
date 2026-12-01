use std::{
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

use eyre::WrapErr;
use futures_util::{SinkExt, StreamExt};
use rise_source::shred::SUBSCRIBE;
use serde::Serialize;
use tokio_tungstenite::tungstenite::Message;

use super::FRAMES;

/// A connection that sends nothing for this long ends the recording.
const SILENCE: Duration = Duration::from_secs(10);

/// How a recording ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    /// `--seconds` passed.
    Seconds,
    /// The stream closed first.
    Closed,
    /// No frame arrived for `SILENCE`, first.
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
    /// The block of the first shred numbered 0: the first block recorded whole. A snapshot of the block
    /// before it is the start of `check`.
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

/// `(block, shred index)` of a shred frame, `None` for any other frame.
fn position(frame: &str) -> Option<(u64, u32)> {
    let v: serde_json::Value = serde_json::from_str(frame).ok()?;
    let r = v.pointer("/params/result")?;
    let n = |key: &str| {
        let x = r.get(key)?;
        x.as_u64()
            .or_else(|| u64::from_str_radix(x.as_str()?.strip_prefix("0x")?, 16).ok())
    };
    Some((n("blockNumber")?, u32::try_from(n("shredIdx")?).ok()?))
}

/// Runs `shreds record`.
pub async fn record(args: RecordArgs) -> eyre::Result<RecordReport> {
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
    let start = Instant::now();
    let end = start + Duration::from_secs(args.seconds);
    while Instant::now() < end {
        // A wait does not run past `end`: a stream that is quiet at the very end has recorded what was asked.
        let wait = (end - Instant::now()).min(SILENCE);
        let msg = match tokio::time::timeout(wait, ws.next()).await {
            Ok(Some(msg)) => msg,
            Ok(None) => {
                report.ended = Ended::Closed;
                break;
            }
            Err(_) => {
                if wait == SILENCE {
                    report.ended = Ended::Silent;
                }
                break;
            }
        };
        let Message::Text(text) = msg? else { continue };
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
    match report.ended {
        Ended::Seconds => {}
        Ended::Closed => eprintln!(
            "shreds record: the stream closed after {} s of {} s",
            report.seconds, args.seconds
        ),
        Ended::Silent => eprintln!(
            "shreds record: the stream was silent for {} s after {} s of {} s",
            SILENCE.as_secs(),
            report.seconds,
            args.seconds
        ),
    }
    Ok(report)
}
