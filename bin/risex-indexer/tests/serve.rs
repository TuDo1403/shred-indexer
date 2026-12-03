//! The health verdict and the metrics listener, against clients that behave and clients that do not.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    future::pending,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use rise_engine::{
    drive::DriveTick,
    latency::Histogram,
    phase::{Event, Phase},
    progress::Progress,
    serve::{READ_TIMEOUT, serve, serve_on_thread},
    status::{Health, HealthLimits, Snapshot, Status, Ticked},
};
use rise_source::shred::StreamStats;
use risex_state::CONTRACTS_TAG;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

fn ticked(edit: impl FnOnce(&mut Ticked)) -> Ticked {
    let mut t = Ticked {
        at: Instant::now(),
        drive: DriveTick {
            blocks: 10,
            pending_tip: 110,
            next_sealed: 110,
            orderer: rise_order::Stats {
                seals_from_shreds: 5,
                ..Default::default()
            },
            stream_gaps: 0,
            seconds_since_shred: 0,
            receipts_since_shreds: 0,
            applied: Histogram::default(),
            fetch_timeouts: 0,
            fetch_errors: 0,
            stalled_seconds_max: 0,
            seconds_since_sealed: 0,
        },
        sealed_backlog: 0,
        sealed_backlog_max: 0,
        pending_errors: 0,
        figures: Vec::new(),
        critical_dead: None,
    };
    edit(&mut t);
    t
}

fn following(edit: impl FnOnce(&mut Ticked)) -> Snapshot {
    Snapshot {
        ticked: Some(Arc::new(ticked(edit))),
        ticked_age: Some(Duration::from_secs(1)),
        phase: Phase::Live,
        ..Snapshot::default()
    }
}

fn why(snapshot: &Snapshot) -> Vec<&'static str> {
    match snapshot.health(&HealthLimits::default()) {
        Health::Unhealthy(why) => why,
        other => panic!("wanted unhealthy, got {other:?}"),
    }
}

/// State by state.
#[test]
fn a_run_that_follows_is_healthy() {
    assert_eq!(
        following(|_| {}).health(&HealthLimits::default()),
        Health::Ok
    );
}

#[test]
fn catch_up_is_starting_not_unhealthy() {
    let catching_up = Snapshot {
        phase: Phase::CatchingUp,
        ..following(|t| {
            t.drive.orderer.seals_from_shreds = 0;
            t.drive.pending_tip = 5_000;
            t.drive.next_sealed = 100;
            // Shreds arrive during a catch-up too: the stream is up, only not yet used.
            t.drive.seconds_since_shred = 2;
            t.drive.receipts_since_shreds = 4_000;
        })
    };
    assert_eq!(
        catching_up.health(&HealthLimits::default()),
        Health::Starting { behind: 4_900 }
    );
    // Not a single tick yet: just as much a start.
    assert_eq!(
        Snapshot::default().health(&HealthLimits::default()),
        Health::Starting { behind: 0 }
    );
}

#[test]
fn each_unhealthy_reason_stands_alone() {
    let stopped = Snapshot {
        stopped: Some((5, 0)),
        ..following(|_| {})
    };
    assert_eq!(why(&stopped), ["the run stopped on a cause"]);
    let condemned = Snapshot {
        condemned: Some((5, 0)),
        ..following(|_| {})
    };
    assert_eq!(
        why(&condemned),
        ["the run went on past a cause: its state is condemned"]
    );
    let dead = following(|t| t.critical_dead = Some(2));
    assert_eq!(why(&dead), ["a critical plugin's worker is dead"]);
    let log = Snapshot {
        log: Some(rise_log::LogStats {
            failed: true,
            ..Default::default()
        }),
        ..following(|_| {})
    };
    assert_eq!(why(&log), ["the event log failed"]);
    let stuck = Snapshot {
        ticked_age: Some(Duration::from_secs(31)),
        ..following(|_| {})
    };
    assert_eq!(
        why(&stuck),
        ["the pending thread has not ticked: it is stuck"]
    );
    let silent = following(|t| {
        t.drive.seconds_since_shred = 31;
        t.drive.receipts_since_shreds = 3;
    });
    assert_eq!(why(&silent), ["no shred while sealed blocks advance"]);
    // The orderer never buffers more than 64 blocks past the sealed side, so "behind" cannot be told by
    // block numbers: a sealed side that stands still while shreds arrive is what shows it.
    let stalled = following(|t| t.drive.seconds_since_sealed = 61);
    assert_eq!(
        why(&stalled),
        ["the sealed side has not advanced while shreds arrive"]
    );
}

/// Review finding C1: a node that answers "not yet" for ever, or hangs, leaves the sealed side standing while
/// shreds keep coming: that is unhealthy. A halted chain (no shreds either) is not.
#[test]
fn a_stalled_sealed_side_is_unhealthy_only_while_shreds_arrive() {
    let halted = following(|t| {
        t.drive.seconds_since_sealed = 600;
        t.drive.seconds_since_shred = 600;
    });
    assert_eq!(halted.health(&HealthLimits::default()), Health::Ok);
    let stalled = following(|t| t.drive.seconds_since_sealed = 600);
    assert_eq!(
        why(&stalled),
        ["the sealed side has not advanced while shreds arrive"]
    );
}

/// Review finding I1: a stream that never delivers (wrong --ws) while every block seals from receipts is
/// unhealthy from the start, not `Starting` for ever.
#[test]
fn a_stream_that_never_delivers_is_unhealthy_during_catch_up_too() {
    let silent = Snapshot {
        phase: Phase::CatchingUp,
        ..following(|t| {
            t.drive.orderer.seals_from_shreds = 0;
            t.drive.seconds_since_shred = 900;
            t.drive.receipts_since_shreds = 4_000;
        })
    };
    assert_eq!(why(&silent), ["no shred while sealed blocks advance"]);
}

#[test]
fn a_quiet_stream_while_nothing_seals_is_not_a_fault() {
    // No shred for a long time, and no block came from receipts either: the chain itself is quiet.
    let quiet = following(|t| t.drive.seconds_since_shred = 600);
    assert_eq!(quiet.health(&HealthLimits::default()), Health::Ok);
}

#[test]
fn two_reasons_list_both() {
    let both = Snapshot {
        stopped: Some((5, 0)),
        ticked_age: Some(Duration::from_secs(40)),
        ..following(|t| t.critical_dead = Some(0))
    };
    assert_eq!(why(&both).len(), 3);
}

/// Tells `status` the run has gone live: a block sealed from shreds.
fn go_live(status: &Status) {
    let progress = Arc::new(Progress::new(0));
    progress.phase().apply(Event::Started);
    progress.phase().apply(Event::Sealed { from_shreds: true });
    status.attach(progress);
}

/// A listener on a free port, over a status that has ticked, and the task that serves it.
async fn listening() -> (SocketAddr, Arc<Status>, tokio::task::JoinHandle<()>) {
    let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
    go_live(&status);
    status.tick(ticked(|_| {}));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(serve(
        listener,
        Arc::clone(&status),
        HealthLimits::default(),
        pending(),
    ));
    (addr, Arc::clone(&status), task)
}

/// Sends `request` and returns everything the server answers before it closes.
async fn ask(addr: SocketAddr, request: &str) -> String {
    let mut conn = TcpStream::connect(addr).await.unwrap();
    conn.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut answer)).await;
    String::from_utf8_lossy(&answer).into_owned()
}

#[tokio::test]
async fn metrics_and_health_are_served_and_the_rest_is_refused() {
    let (addr, _status, _task) = listening().await;
    let metrics = ask(addr, "GET /metrics HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert!(metrics.starts_with("HTTP/1.1 200 OK"), "{metrics}");
    assert!(metrics.contains("Content-Type: text/plain; version=0.0.4"));
    assert!(metrics.contains("shred_indexer_build_info{"));
    let health = ask(addr, "GET /healthz HTTP/1.1\r\n\r\n").await;
    assert!(
        health.starts_with("HTTP/1.1 200 OK") && health.ends_with("ok\n"),
        "{health}"
    );
    assert!(
        ask(addr, "GET /other HTTP/1.1\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        ask(addr, "POST /metrics HTTP/1.1\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 405")
    );
    assert!(ask(addr, "nonsense\r\n").await.starts_with("HTTP/1.1 400"));
}

#[tokio::test]
async fn an_unhealthy_run_answers_503_with_its_reasons() {
    let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
    status.tick(ticked(|t| t.critical_dead = Some(0)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, status, HealthLimits::default(), pending()));
    let health = ask(addr, "GET /healthz HTTP/1.1\r\n\r\n").await;
    assert!(health.starts_with("HTTP/1.1 503"), "{health}");
    assert!(
        health.ends_with("a critical plugin's worker is dead\n"),
        "{health}"
    );
}

/// A client that sends nothing, or a byte at a time, is closed when the time is up.
#[tokio::test]
async fn a_silent_client_and_a_slow_one_are_closed_at_the_read_timeout() {
    let (addr, _status, _task) = listening().await;
    let mut silent = TcpStream::connect(addr).await.unwrap();
    let mut slow = TcpStream::connect(addr).await.unwrap();
    let began = Instant::now();
    let dribble = async {
        for byte in b"GET /metrics HTTP/1.1" {
            if slow.write_all(&[*byte]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    };
    let closed = async {
        let mut sink = Vec::new();
        silent.read_to_end(&mut sink).await.unwrap();
        assert!(sink.is_empty(), "nothing to answer");
        began.elapsed()
    };
    let (took, ()) = tokio::join!(closed, dribble);
    assert!(
        took >= READ_TIMEOUT && took < READ_TIMEOUT + Duration::from_secs(1),
        "{took:?}"
    );
    let mut rest = Vec::new();
    // The slow client's line never completed in time: it was closed too, without an answer.
    let _ = tokio::time::timeout(Duration::from_secs(1), slow.read_to_end(&mut rest)).await;
    assert!(rest.is_empty(), "{rest:?}");
}

#[tokio::test]
async fn a_request_of_ten_megabytes_is_refused_and_closed() {
    let (addr, _status, _task) = listening().await;
    let mut conn = TcpStream::connect(addr).await.unwrap();
    let junk = vec![b'a'; 64 * 1024];
    let sent = tokio::time::timeout(Duration::from_secs(1), async {
        let mut sent = 0;
        while sent < 10 * 1024 * 1024 {
            if conn.write_all(&junk).await.is_err() {
                break;
            }
            sent += junk.len();
        }
        sent
    })
    .await;
    // The server stopped reading after 4,096 bytes and closed: the sender cannot get 10 MB through.
    assert!(
        sent.as_ref().map_or(true, |sent| *sent < 10 * 1024 * 1024),
        "{sent:?}"
    );
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), conn.read_to_end(&mut answer)).await;
    assert!(
        String::from_utf8_lossy(&answer).is_empty()
            || String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 400")
    );
    // And the next client is served.
    assert!(
        ask(addr, "GET /healthz HTTP/1.1\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 200")
    );
}

/// Many idle connections hold no more than the cap, do not delay the pending thread's tick, and are gone
/// when their time is up.
#[tokio::test]
async fn idle_connections_are_capped_and_do_not_slow_the_tick() {
    let (addr, status, _task) = listening().await;
    let mut idle = Vec::new();
    // Past the kernel's queue a connect is refused or times out: that is the flood being turned away.
    for _ in 0..1_000 {
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_millis(50), TcpStream::connect(addr)).await
        {
            idle.push(conn);
        }
    }
    assert!(idle.len() > 16, "{}", idle.len());
    // The cap's worth are held; a real client now is dropped or waits: it must not get a wrong answer.
    let during = ask(addr, "GET /healthz HTTP/1.1\r\n\r\n").await;
    assert!(
        during.is_empty() || during.starts_with("HTTP/1.1 200"),
        "{during}"
    );
    let began = Instant::now();
    status.tick(ticked(|_| {}));
    // A tick that waited on an idle connection would wait for its read timeout: a quarter of it is the bound.
    assert!(began.elapsed() < READ_TIMEOUT / 4, "{:?}", began.elapsed());
    tokio::time::sleep(READ_TIMEOUT + Duration::from_secs(1)).await;
    assert!(
        ask(addr, "GET /healthz HTTP/1.1\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 200")
    );
}

/// Review finding I3: a flood is accepted and closed, which costs a thread; it must not be a thread of the runtime
/// that decodes sealed blocks and reads the shred stream. The listener has a thread and a runtime of its own,
/// and ends when its guard is dropped.
#[test]
fn the_listener_runs_on_a_thread_of_its_own_and_ends_with_its_guard() {
    let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // No tokio runtime on this thread: the listener brings its own.
    let guard = serve_on_thread(listener, status, HealthLimits::default()).unwrap();
    let mut conn = std::net::TcpStream::connect(addr).unwrap();
    std::io::Write::write_all(&mut conn, b"GET /healthz HTTP/1.1\r\n\r\n").unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut conn, &mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    drop(guard);
    // Dropping joined the thread: nobody listens any more.
    assert!(std::net::TcpStream::connect(addr).is_err());
}

#[tokio::test]
async fn the_listener_ends_with_its_stop() {
    let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(serve(listener, status, HealthLimits::default(), async {
        let _ = stopped.await;
    }));
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}
