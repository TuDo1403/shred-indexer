//! What the consumers do with the intents and the alerts a worker raises: the dry-run executor writes the
//! intents it sends, the sink writes the alerts that change and keeps the gauge's set.
//!
//! One [`Dispatch`] serves every plugin of a run: an intent's key and an alert's name and subject mean the same
//! whoever raised them, and each file has one writer. A file is made when its first line is written, so a run
//! whose plugins raise nothing leaves none. It sits in the directory the run writes its other lines to.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use rise_plugin::{Alert, At, Intent};
use serde_json::{Value, json};
use tracing::{error, info, warn};

use super::{
    alerts::{Owner, Sink, Transition},
    executor::Executor,
};
use crate::live::Live;

/// One JSON-lines file, made when its first line is.
#[derive(Debug)]
struct Lines {
    path: Option<PathBuf>,
    out: Option<BufWriter<File>>,
}

impl Lines {
    const fn new(path: Option<PathBuf>) -> Self {
        Self { path, out: None }
    }

    fn write(&mut self, line: &Value) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.out.is_none() {
            self.out = Some(BufWriter::new(File::create(path)?));
        }
        match self.out.as_mut() {
            Some(out) => writeln!(out, "{line}"),
            None => Ok(()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.as_mut().map_or(Ok(()), Write::flush)
    }
}

#[derive(Debug)]
struct Inner {
    executor: Executor,
    sink: Sink,
    intents: Lines,
    alerts: Lines,
    live: Arc<Live>,
    /// The block the run started on: no effect is of an earlier one.
    start: u64,
    /// A failed write was logged: the same disk fails every one after it.
    logged: bool,
    changes: Vec<Transition>,
}

/// The executor and the sink of a run, behind the one lock the consumers of its plugins share. Each takes it for
/// a message that carries effects or a full set, which most never do.
#[derive(Debug)]
pub struct Dispatch(Mutex<Inner>);

fn position(at: At) -> Value {
    json!({ "block": at.block, "tx": at.tx })
}

impl Dispatch {
    /// A dispatch that writes `intents.jsonl` and `alerts.jsonl` under `dir` (none: it writes nothing), and keeps
    /// the set of alerts that are on in `live`, where the metrics read it. A run that starts on `block` has its
    /// start's effects, whose position says block 0, judged and written as of `block`.
    pub fn new(dir: Option<PathBuf>, live: Arc<Live>, block: u64) -> Self {
        let file = |name: &str| dir.as_ref().map(|dir| dir.join(name));
        let mut executor = Executor::default();
        executor.at(block);
        Self(Mutex::new(Inner {
            executor,
            sink: Sink::default(),
            intents: Lines::new(file("intents.jsonl")),
            alerts: Lines::new(file("alerts.jsonl")),
            live,
            start: block,
            logged: false,
            changes: Vec::new(),
        }))
    }

    /// Takes what the worker `owner` raised at `at`: `full` when it is all the worker holds. Returns how many writes failed.
    pub(super) fn take(
        &self,
        owner: Owner,
        at: At,
        full: bool,
        intents: &[Intent],
        alerts: &[Alert],
    ) -> u64 {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *guard;
        let at = At {
            block: at.block.max(inner.start),
            ..at
        };
        let mut failed = 0;
        let mut written = |result: std::io::Result<()>| {
            if let Err(why) = result {
                failed += 1;
                if !inner.logged {
                    inner.logged = true;
                    error!(%why, "the effects of a plugin cannot be written: its lines are lost");
                }
            }
        };
        if !intents.is_empty() {
            inner.executor.at(at.block);
            for intent in intents {
                if inner.executor.offer(intent.key, intent.deadline_block) {
                    written(inner.intents.write(&json!({
                        "at": position(at),
                        "key": intent.key.to_string(),
                        "to": intent.to.to_string(),
                        "data": intent.data.to_string(),
                        "deadline_block": intent.deadline_block,
                        "priority": intent.priority,
                    })));
                }
            }
            written(inner.intents.flush());
        }
        inner.changes.clear();
        inner.sink.take(owner, full, alerts, &mut inner.changes);
        for change in &inner.changes {
            let Transition {
                name,
                subject,
                active,
                severity,
                value,
            } = change;
            if *active {
                warn!(name, subject, ?severity, value = ?value, "alert raised");
            } else {
                info!(name, subject, "alert cleared");
            }
            let mut set = inner
                .live
                .alerts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *active {
                set.insert((name, *subject), *severity);
            } else {
                set.remove(&(name, *subject));
            }
            drop(set);
            written(inner.alerts.write(&json!({
                "at": position(at),
                "name": name,
                "subject": subject,
                "active": active,
                "severity": format!("{severity:?}"),
                "value": value.map(|value| value.to_string()),
            })));
        }
        if !inner.changes.is_empty() {
            written(inner.alerts.flush());
        }
        failed
    }
}
