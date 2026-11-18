use std::{
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

use eyre::WrapErr;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio_tungstenite::tungstenite::Message;

use super::FRAMES;

/// The subscription the indexer makes: state changes and receipts with every shred.
const SUBSCRIBE: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["shreds",true]}"#;

/// A connection that sends nothing for this long ends the recording.
const SILENCE: Duration = Duration::from_secs(10);

/// Arguments of `shreds record`.
#[derive(Debug, clap::Args)]
pub struct RecordArgs {
    /// The shred stream, as the indexer's `--ws`.
    #[arg(long)]
    pub ws: url::Url,
    /// How long to record.
    #[arg(long)]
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
    /// The block of the first shred numbered 0: the first block recorded whole. A snapshot of the block
    /// before it is the start of `check`.
    pub first_whole_block: Option<u64>,
    /// The last `(block, shred)` seen.
    pub last: Option<(u64, u32)>,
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
        first_whole_block: None,
        last: None,
    };
    let end = Instant::now() + Duration::from_secs(args.seconds);
    while Instant::now() < end {
        let Ok(Some(msg)) = tokio::time::timeout(SILENCE, ws.next()).await else {
            break;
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
    Ok(report)
}
