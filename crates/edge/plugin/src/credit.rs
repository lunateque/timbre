//! Per-stream credit-based flow control for `timbre-provider-v1` `DATA` streams.
//!
//! There is intentionally NO connection-level window: each active `DATA` stream
//! gets its own [`INITIAL_WINDOW`] (256 KiB), capped at
//! [`MAX_CONCURRENT_DATA_STREAMS`] (32) concurrent streams for a hard 8 MiB
//! ceiling per plugin process.

use crate::failures::{PluginFailure, ProtocolViolation};
use crate::frame::FrameType;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use timbre_kernel::Fallible;

pub use crate::frame::MAX_DATA_FRAME;

/// Initial per-stream receive credit window in bytes (256 KiB).
pub const INITIAL_WINDOW: u32 = 262_144;
/// Drained byte threshold that triggers a `WINDOW` refill frame (64 KiB).
pub const WINDOW_REFILL_THRESHOLD: u32 = 65_536;
/// Maximum simultaneous `DATA` streams per plugin (32 * 256 KiB = 8 MiB RAM).
pub const MAX_CONCURRENT_DATA_STREAMS: usize = 32;
/// Grace period during which late `DATA` frames after `CANCEL` are silently dropped.
pub const CANCEL_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// Hard cap on remembered cancelled stream ids so floods cannot grow memory.
const MAX_CANCELLED_TRACKED: usize = 4_096;

/// Outcome of accounting for an incoming `DATA` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataAction {
    /// Frame fits within the stream's granted credit window and should be delivered.
    Deliver,
    /// Stream was recently cancelled; frame was silently dropped and counted.
    DropLate {
        /// Cumulative late frames dropped on this connection.
        total_dropped: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct StreamCredit {
    remaining_window: u32,
    drained_pending: u32,
    remote_ended: bool,
}

/// Tracks per-stream receive windows, concurrent `DATA` stream limits, and
/// post-`CANCEL` grace drop windows for one plugin connection.
#[derive(Debug)]
pub struct CreditTracker {
    active: HashMap<u32, StreamCredit>,
    cancelled: HashMap<u32, Instant>,
    late_data_dropped: u64,
    initial_window: u32,
    refill_threshold: u32,
    max_streams: usize,
    cancel_grace: Duration,
}

impl Default for CreditTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl CreditTracker {
    /// Create a tracker using the `timbre-provider-v1` flow-control constants.
    pub fn new() -> Self {
        Self {
            active: HashMap::new(),
            cancelled: HashMap::new(),
            late_data_dropped: 0,
            initial_window: INITIAL_WINDOW,
            refill_threshold: WINDOW_REFILL_THRESHOLD,
            max_streams: MAX_CONCURRENT_DATA_STREAMS,
            cancel_grace: CANCEL_GRACE_PERIOD,
        }
    }

    /// Override the post-`CANCEL` grace period (useful for deterministic tests).
    #[must_use]
    pub fn with_cancel_grace(mut self, grace: Duration) -> Self {
        self.cancel_grace = grace;
        self
    }

    /// Reserve a concurrent `DATA` stream slot and grant [`INITIAL_WINDOW`].
    ///
    /// # Errors
    /// Returns [`PluginFailure::Busy`] (`503 plugin.busy`) when
    /// [`MAX_CONCURRENT_DATA_STREAMS`] are already active.
    pub fn open_stream(&mut self, stream_id: u32) -> Fallible {
        if self.active.len() >= self.max_streams {
            return Err(PluginFailure::Busy {
                active: self.active.len(),
                max: self.max_streams,
            }
            .boxed());
        }
        self.active.insert(
            stream_id,
            StreamCredit {
                remaining_window: self.initial_window,
                drained_pending: 0,
                remote_ended: false,
            },
        );
        Ok(())
    }

    /// Account for an incoming `DATA` frame of `payload_len` bytes.
    ///
    /// # Errors
    /// Returns [`ProtocolViolation::WindowExceeded`] when `payload_len` exceeds
    /// the stream's remaining window, or [`ProtocolViolation::UnexpectedFrame`]
    /// when `stream_id` is neither active nor within the post-`CANCEL` grace period.
    pub fn on_data(
        &mut self,
        stream_id: u32,
        payload_len: usize,
        end_stream: bool,
        now: Instant,
    ) -> Result<DataAction, ProtocolViolation> {
        if let Some(credit) = self.active.get_mut(&stream_id) {
            if credit.remote_ended {
                return Err(ProtocolViolation::UnexpectedFrame {
                    frame_type: FrameType::Data.as_byte(),
                    stream_id,
                });
            }
            let len_u32 = u32::try_from(payload_len).unwrap_or(u32::MAX);
            if len_u32 > credit.remaining_window {
                return Err(ProtocolViolation::WindowExceeded {
                    stream_id,
                    attempted: payload_len,
                    remaining: credit.remaining_window,
                });
            }
            credit.remaining_window -= len_u32;
            if end_stream {
                credit.remote_ended = true;
            }
            return Ok(DataAction::Deliver);
        }

        self.prune_cancelled(now);
        if self.cancelled.contains_key(&stream_id) {
            self.late_data_dropped = self.late_data_dropped.saturating_add(1);
            return Ok(DataAction::DropLate {
                total_dropped: self.late_data_dropped,
            });
        }
        Err(ProtocolViolation::UnexpectedFrame {
            frame_type: FrameType::Data.as_byte(),
            stream_id,
        })
    }

    /// Record `bytes` drained by the consumer and return a `WINDOW` increment
    /// once accumulated drained bytes reach [`WINDOW_REFILL_THRESHOLD`].
    pub fn on_drain(&mut self, stream_id: u32, bytes: usize) -> Option<u32> {
        let credit = self.active.get_mut(&stream_id)?;
        if credit.remote_ended || bytes == 0 {
            return None;
        }
        let drained = u32::try_from(bytes).unwrap_or(u32::MAX);
        credit.drained_pending = credit.drained_pending.saturating_add(drained);
        if credit.drained_pending < self.refill_threshold {
            return None;
        }
        let headroom = self.initial_window.saturating_sub(credit.remaining_window);
        let grant = credit.drained_pending.min(headroom);
        credit.drained_pending = 0;
        if grant == 0 {
            return None;
        }
        credit.remaining_window += grant;
        Some(grant)
    }

    /// Mark a stream as ended by the remote peer (for example `RESP` with `FLAG_END`).
    pub fn mark_remote_ended(&mut self, stream_id: u32) {
        if let Some(credit) = self.active.get_mut(&stream_id) {
            credit.remote_ended = true;
        }
    }

    /// Cancel `stream_id`, freeing its slot and remembering it for `cancel_grace`.
    pub fn cancel_stream(&mut self, stream_id: u32, now: Instant) {
        self.active.remove(&stream_id);
        self.prune_cancelled(now);
        if self.cancelled.len() >= MAX_CANCELLED_TRACKED
            && let Some((&oldest_id, _)) = self.cancelled.iter().min_by_key(|(_, ts)| **ts)
        {
            self.cancelled.remove(&oldest_id);
        }
        self.cancelled.insert(stream_id, now);
    }

    /// Check whether `stream_id` is within the post-`CANCEL` grace period.
    pub fn is_recently_cancelled(&mut self, stream_id: u32, now: Instant) -> bool {
        self.prune_cancelled(now);
        self.cancelled.contains_key(&stream_id)
    }

    /// Release an active `DATA` stream slot once the consumer finishes draining.
    pub fn close_stream(&mut self, stream_id: u32) {
        self.active.remove(&stream_id);
    }

    /// Current count of active concurrent `DATA` streams.
    pub fn active_streams(&self) -> usize {
        self.active.len()
    }

    /// Remaining granted credit window in bytes for an active stream.
    pub fn remaining_window(&self, stream_id: u32) -> Option<u32> {
        self.active.get(&stream_id).map(|c| c.remaining_window)
    }

    /// Total late `DATA` frames dropped during post-`CANCEL` grace windows.
    pub fn late_data_dropped(&self) -> u64 {
        self.late_data_dropped
    }

    fn prune_cancelled(&mut self, now: Instant) {
        let grace = self.cancel_grace;
        self.cancelled
            .retain(|_, cancelled_at| now.saturating_duration_since(*cancelled_at) < grace);
    }
}
