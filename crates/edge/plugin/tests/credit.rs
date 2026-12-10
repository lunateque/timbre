//! Unit/integration tests for per-stream credit flow control and bounded
//! `stderr` rate limiting.

use std::sync::Arc;
use std::time::{Duration, Instant};
use timbre_edge_plugin::credit::{
    CANCEL_GRACE_PERIOD, CreditTracker, DataAction, INITIAL_WINDOW, MAX_CONCURRENT_DATA_STREAMS,
    MAX_DATA_FRAME, WINDOW_REFILL_THRESHOLD,
};
use timbre_edge_plugin::failures::{BUSY, ProtocolViolation};
use timbre_edge_plugin::stderr::{
    MAX_STDERR_LINE_BYTES, STDERR_RATE_LIMIT_PER_SEC, StderrDecision, StderrRateLimiter,
    drain_stderr, read_bounded_line,
};
use timbre_kernel::testing::Shared;
use timbre_kernel::{Ctx, Format, LogFilter, Logger, Registry, ThreadRuntime};
use tokio::io::{AsyncWriteExt as _, BufReader};

#[test]
fn valid_refill_emits_window_at_64kib_threshold() {
    let mut tracker = CreditTracker::new();
    let now = Instant::now();
    tracker.open_stream(1).unwrap();
    assert_eq!(tracker.remaining_window(1), Some(INITIAL_WINDOW));

    // Receive four 16 KiB DATA frames (64 KiB total).
    for _ in 0..4 {
        let action = tracker
            .on_data(1, MAX_DATA_FRAME as usize, false, now)
            .unwrap();
        assert_eq!(action, DataAction::Deliver);
    }
    assert_eq!(
        tracker.remaining_window(1),
        Some(INITIAL_WINDOW - WINDOW_REFILL_THRESHOLD)
    );

    // Draining 48 KiB is below 64 KiB -> no refill yet.
    for _ in 0..3 {
        assert_eq!(tracker.on_drain(1, MAX_DATA_FRAME as usize), None);
    }
    // Draining the 4th 16 KiB reaches 64 KiB -> emits WINDOW(65_536).
    assert_eq!(
        tracker.on_drain(1, MAX_DATA_FRAME as usize),
        Some(WINDOW_REFILL_THRESHOLD)
    );
    assert_eq!(tracker.remaining_window(1), Some(INITIAL_WINDOW));
}

#[test]
fn window_overrun_returns_protocol_violation() {
    let mut tracker = CreditTracker::new();
    let now = Instant::now();
    tracker.open_stream(1).unwrap();

    // Exhaust exact 256 KiB window (16 * 16 KiB).
    for _ in 0..16 {
        assert_eq!(
            tracker
                .on_data(1, MAX_DATA_FRAME as usize, false, now)
                .unwrap(),
            DataAction::Deliver
        );
    }
    assert_eq!(tracker.remaining_window(1), Some(0));

    // Even 1 extra byte violates the granted credit window.
    let err = tracker.on_data(1, 1, false, now).unwrap_err();
    assert_eq!(
        err,
        ProtocolViolation::WindowExceeded {
            stream_id: 1,
            attempted: 1,
            remaining: 0,
        }
    );
}

#[test]
fn thirty_third_concurrent_data_stream_returns_503_busy() {
    let mut tracker = CreditTracker::new();
    for idx in 0..MAX_CONCURRENT_DATA_STREAMS {
        let stream_id = u32::try_from(idx * 2 + 1).unwrap();
        tracker.open_stream(stream_id).unwrap();
    }
    assert_eq!(tracker.active_streams(), 32);

    let err = tracker.open_stream(65).unwrap_err();
    assert_eq!(err.code(), BUSY);
    assert_eq!(err.status(), 503);

    // Closing one stream frees a slot immediately.
    tracker.close_stream(1);
    assert_eq!(tracker.active_streams(), 31);
    tracker.open_stream(65).unwrap();
    assert_eq!(tracker.active_streams(), 32);
}

#[test]
fn post_cancel_late_data_is_dropped_within_five_seconds_and_rejected_after() {
    let mut tracker = CreditTracker::new();
    let t0 = Instant::now();
    tracker.open_stream(7).unwrap();
    tracker.cancel_stream(7, t0);
    assert_eq!(tracker.active_streams(), 0);

    // Late frames arriving within 5 seconds are dropped and counted, not violations.
    assert_eq!(
        tracker.on_data(7, 1024, false, t0 + Duration::from_secs(1)),
        Ok(DataAction::DropLate { total_dropped: 1 })
    );
    assert_eq!(
        tracker.on_data(7, 2048, true, t0 + Duration::from_millis(4_999)),
        Ok(DataAction::DropLate { total_dropped: 2 })
    );
    assert_eq!(tracker.late_data_dropped(), 2);

    // Once the 5-second grace expires, frames on that stream are unexpected.
    let err = tracker
        .on_data(7, 64, false, t0 + CANCEL_GRACE_PERIOD)
        .unwrap_err();
    assert!(matches!(
        err,
        ProtocolViolation::UnexpectedFrame { stream_id: 7, .. }
    ));
}

#[test]
fn remote_ended_stream_stops_window_refills_and_rejects_extra_data() {
    let mut tracker = CreditTracker::new();
    let now = Instant::now();
    tracker.open_stream(3).unwrap();
    assert_eq!(
        tracker.on_data(3, 16_384, true, now),
        Ok(DataAction::Deliver)
    );
    // Remote already ended the stream: draining does not emit WINDOW frames.
    assert_eq!(tracker.on_drain(3, 65_536), None);
    // Sending another DATA frame after FLAG_END is a protocol violation.
    let err = tracker.on_data(3, 1, false, now).unwrap_err();
    assert!(matches!(
        err,
        ProtocolViolation::UnexpectedFrame { stream_id: 3, .. }
    ));
    // Slot stays counted until the consumer closes the stream.
    assert_eq!(tracker.active_streams(), 1);
    tracker.close_stream(3);
    assert_eq!(tracker.active_streams(), 0);
}

#[test]
fn stderr_rate_limiter_enforces_fifty_lines_per_sec_and_counts_drops() {
    let t0 = Instant::now();
    let mut limiter = StderrRateLimiter::new(STDERR_RATE_LIMIT_PER_SEC, t0);

    for _ in 0..50 {
        assert_eq!(
            limiter.check(t0),
            StderrDecision::Allow { dropped_before: 0 }
        );
    }
    for _ in 0..15 {
        assert_eq!(limiter.check(t0), StderrDecision::Drop);
    }
    assert_eq!(limiter.total_dropped(), 15);
    assert_eq!(limiter.pending_dropped(), 15);

    // 20 ms later, 1 token refills and reports the 15 dropped lines.
    assert_eq!(
        limiter.check(t0 + Duration::from_millis(20)),
        StderrDecision::Allow { dropped_before: 15 }
    );
    assert_eq!(limiter.pending_dropped(), 0);
    assert_eq!(limiter.total_dropped(), 15);
}

#[tokio::test]
async fn stderr_drainer_caps_lines_at_8kib_and_logs_untrusted_text() {
    let (mut writer, reader) = tokio::io::duplex(65_536);
    let mut long_line = vec![b'A'; 20_000];
    long_line.push(b'\n');
    long_line.extend_from_slice(b"second\x1b[31mline\n");
    writer.write_all(&long_line).await.unwrap();
    drop(writer);

    let mut br = BufReader::new(reader);
    let mut out = Vec::new();
    let truncated = read_bounded_line(&mut br, &mut out, MAX_STDERR_LINE_BYTES)
        .await
        .unwrap();
    assert!(truncated);
    assert_eq!(out.len(), MAX_STDERR_LINE_BYTES);

    out.clear();
    let truncated2 = read_bounded_line(&mut br, &mut out, MAX_STDERR_LINE_BYTES)
        .await
        .unwrap();
    assert!(!truncated2);
    assert_eq!(out, b"second\x1b[31mline");

    // Full drain_stderr integration verifying log events and rate-limit drops.
    let sink = Shared::default();
    let filter = LogFilter::parse("debug").unwrap();
    let logger = Logger::new(
        filter,
        Format::Json,
        Box::new(sink.clone()),
        timbre_kernel::testing::fixed,
    );
    let kernel = Registry::new().finish(logger, Arc::new(ThreadRuntime::new()));
    let ctx = Ctx::root(&kernel);

    let (mut w2, r2) = tokio::io::duplex(65_536);
    let write_task = tokio::spawn(async move {
        for i in 0..70 {
            let line = format!("plugin warning {i}\x1b[0m\n");
            w2.write_all(line.as_bytes()).await.unwrap();
        }
        drop(w2);
    });
    let dropped = drain_stderr(ctx, "sc".to_owned(), r2).await;
    write_task.await.unwrap();
    assert!(kernel.flush_log());
    assert!(dropped >= 10, "expected rate-limit drops, got {dropped}");
    assert_ne!(sink.lines_for("plugin.stderr").len(), 0);
    assert_ne!(sink.lines_for("plugin.stderr_dropped").len(), 0);
    assert!(!sink.text().contains('\x1b'));
}
