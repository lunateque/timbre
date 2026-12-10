//! Two-queue priority frame writer and credit-aware [`DataWriter`].
//!
//! Control frames (`Hello`, `Resp`, `Err`, `Pong`, `Window`, `GoAway`,
//! `CredentialsUpdated`) always dequeue strictly ahead of [`FrameType::Data`]
//! frames so keepalives and metadata responses are never head-of-line blocked
//! behind bulk audio streaming.

use crate::frame::{FLAG_END, Frame, FrameType, MAX_DATA_FRAME};
use crate::protocol::PluginError;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

pub(crate) fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn wait_unpoison<'a, T>(cv: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    cv.wait(guard).unwrap_or_else(PoisonError::into_inner)
}

/// Error returned when enqueueing a frame after the writer pipe closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WriterClosed;

struct WriterQueue {
    control: VecDeque<Frame>,
    data: VecDeque<Frame>,
    closed: bool,
    writing: bool,
}

struct WriterInner {
    queue: Mutex<WriterQueue>,
    wake_cv: Condvar,
    drained_cv: Condvar,
    exit_when_drained: AtomicBool,
}

/// Thread-safe handle to the two-queue priority frame writer thread.
#[derive(Clone)]
pub(crate) struct FrameWriter {
    inner: Arc<WriterInner>,
}

impl FrameWriter {
    /// Spawn the dedicated frame writer thread owning `out`.
    pub(crate) fn spawn<W: Write + Send + 'static>(
        mut out: W,
    ) -> io::Result<(Self, JoinHandle<()>)> {
        let inner = Arc::new(WriterInner {
            queue: Mutex::new(WriterQueue {
                control: VecDeque::new(),
                data: VecDeque::new(),
                closed: false,
                writing: false,
            }),
            wake_cv: Condvar::new(),
            drained_cv: Condvar::new(),
            exit_when_drained: AtomicBool::new(false),
        });
        let thread_inner = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("ipc-writer".to_owned())
            .spawn(move || {
                let cap = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384) + 12;
                let mut scratch = Vec::with_capacity(cap);
                loop {
                    let next = {
                        let mut q = lock_unpoison(&thread_inner.queue);
                        loop {
                            if let Some(frame) = q.control.pop_front() {
                                q.writing = true;
                                break Some(frame);
                            }
                            if let Some(frame) = q.data.pop_front() {
                                q.writing = true;
                                break Some(frame);
                            }
                            if q.closed {
                                break None;
                            }
                            q = wait_unpoison(&thread_inner.wake_cv, q);
                        }
                    };
                    let Some(frame) = next else {
                        break;
                    };
                    scratch.clear();
                    let write_ok = frame.encode_into(&mut scratch).is_ok()
                        && out.write_all(&scratch).is_ok()
                        && out.flush().is_ok();

                    let mut q = lock_unpoison(&thread_inner.queue);
                    q.writing = false;
                    if !write_ok {
                        q.closed = true;
                        q.control.clear();
                        q.data.clear();
                        thread_inner.drained_cv.notify_all();
                        break;
                    }
                    if q.control.is_empty() && q.data.is_empty() {
                        thread_inner.drained_cv.notify_all();
                    }
                }
                if thread_inner.exit_when_drained.load(Ordering::Acquire) {
                    std::process::exit(0);
                }
            })?;
        Ok((Self { inner }, handle))
    }

    pub(crate) fn send_control(&self, frame: Frame) -> Result<(), WriterClosed> {
        let mut q = lock_unpoison(&self.inner.queue);
        if q.closed {
            return Err(WriterClosed);
        }
        q.control.push_back(frame);
        self.inner.wake_cv.notify_one();
        Ok(())
    }

    pub(crate) fn send_data(&self, frame: Frame) -> Result<(), WriterClosed> {
        let mut q = lock_unpoison(&self.inner.queue);
        if q.closed {
            return Err(WriterClosed);
        }
        q.data.push_back(frame);
        self.inner.wake_cv.notify_one();
        Ok(())
    }

    /// Purge any unsent queued `Data` frames for `stream_id` and enqueue a
    /// terminal `Err` frame on the priority control queue.
    pub(crate) fn send_stream_error(
        &self,
        stream_id: u32,
        err: &PluginError,
    ) -> Result<(), WriterClosed> {
        let payload = serde_json::to_vec(err).unwrap_or_else(|_| {
            br#"{"code":"internal","message":"failed to encode error","retryable":false}"#.to_vec()
        });
        let frame = if let Ok(f) = Frame::err(stream_id, payload) {
            f
        } else {
            let fallback =
                br#"{"code":"internal","message":"error payload too large","retryable":false}"#
                    .to_vec();
            Frame::err(stream_id, fallback).map_err(|_| WriterClosed)?
        };
        let mut q = lock_unpoison(&self.inner.queue);
        if q.closed {
            return Err(WriterClosed);
        }
        q.data.retain(|queued| queued.header.stream_id != stream_id);
        q.control.push_back(frame);
        self.inner.wake_cv.notify_one();
        Ok(())
    }

    pub(crate) fn is_closed(&self) -> bool {
        lock_unpoison(&self.inner.queue).closed
    }

    pub(crate) fn wait_drained(&self) {
        let mut q = lock_unpoison(&self.inner.queue);
        while !q.closed && (q.writing || !q.control.is_empty() || !q.data.is_empty()) {
            q = wait_unpoison(&self.inner.drained_cv, q);
        }
    }

    pub(crate) fn close(&self) {
        let mut q = lock_unpoison(&self.inner.queue);
        q.closed = true;
        self.inner.wake_cv.notify_all();
        self.inner.drained_cv.notify_all();
    }

    pub(crate) fn close_and_exit_when_drained(&self) {
        self.inner.exit_when_drained.store(true, Ordering::Release);
        self.close();
    }
}

struct FlowState {
    credit: u64,
    closed: bool,
}

/// Per-stream cancellation and flow-control credit state shared between the
/// `stdin` reader thread, [`crate::RequestCtx`], and [`DataWriter`].
pub(crate) struct StreamState {
    cancelled: AtomicBool,
    flow: Mutex<FlowState>,
    flow_cv: Condvar,
}

impl StreamState {
    pub(crate) fn new(initial_window: u32) -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            flow: Mutex::new(FlowState {
                credit: u64::from(initial_window),
                closed: false,
            }),
            flow_cv: Condvar::new(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn add_credit(&self, increment: u32) {
        let mut flow = lock_unpoison(&self.flow);
        flow.credit = flow.credit.saturating_add(u64::from(increment));
        self.flow_cv.notify_all();
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let mut flow = lock_unpoison(&self.flow);
        flow.closed = true;
        self.flow_cv.notify_all();
    }

    pub(crate) fn close(&self) {
        let mut flow = lock_unpoison(&self.flow);
        flow.closed = true;
        self.flow_cv.notify_all();
    }

    fn take_credit(&self, max_want: usize, writer: &FrameWriter) -> Option<usize> {
        let mut flow = lock_unpoison(&self.flow);
        while flow.credit == 0 {
            if self.is_cancelled() || flow.closed || writer.is_closed() {
                return None;
            }
            flow = wait_unpoison(&self.flow_cv, flow);
        }
        if self.is_cancelled() || flow.closed || writer.is_closed() {
            return None;
        }
        let avail = usize::try_from(flow.credit).unwrap_or(usize::MAX);
        let grant = max_want.min(avail);
        flow.credit -= u64::try_from(grant).unwrap_or(0);
        Some(grant)
    }
}

/// Credit-aware streaming body writer passed to [`crate::ResponseOutcome::Stream`].
///
/// Splits writes into [`FrameType::Data`] frames of at most the negotiated
/// `max_data_frame` size (`<= 16_384` bytes), parks on a condition variable
/// when per-stream window credit reaches zero, and wakes immediately on
/// `Window`, `Cancel`, or connection shutdown.
pub struct DataWriter {
    stream_id: u32,
    max_data_frame: usize,
    stream: Arc<StreamState>,
    writer: FrameWriter,
    sent_end: Arc<AtomicBool>,
}

impl DataWriter {
    pub(crate) fn new(
        stream_id: u32,
        max_data_frame: usize,
        stream: Arc<StreamState>,
        writer: FrameWriter,
        sent_end: Arc<AtomicBool>,
    ) -> Self {
        let cap = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384);
        Self {
            stream_id,
            max_data_frame: max_data_frame.clamp(1, cap),
            stream,
            writer,
            sent_end,
        }
    }

    /// Returns `true` if the host cancelled this stream.
    pub fn is_cancelled(&self) -> bool {
        self.stream.is_cancelled()
    }

    /// Write `bytes` as one or more credit-controlled `Data` frames.
    ///
    /// # Errors
    /// Returns [`PluginError::cancelled`] if the stream was cancelled or the
    /// IPC pipe closed while waiting for window credit.
    pub fn write_chunk(&mut self, mut bytes: &[u8]) -> Result<(), PluginError> {
        while !bytes.is_empty() {
            if self.stream.is_cancelled() || self.writer.is_closed() {
                return Err(PluginError::cancelled());
            }
            let want = bytes.len().min(self.max_data_frame);
            let Some(grant) = self.stream.take_credit(want, &self.writer) else {
                return Err(PluginError::cancelled());
            };
            let Some((chunk, rest)) = bytes.split_at_checked(grant) else {
                return Err(PluginError::internal("chunk split out of bounds"));
            };
            let frame = Frame::data(self.stream_id, 0, chunk.to_vec())
                .map_err(|err| PluginError::internal(err.to_string()))?;
            if self.writer.send_data(frame).is_err() {
                return Err(PluginError::cancelled());
            }
            bytes = rest;
        }
        Ok(())
    }

    /// Block until all frames queued so far have been written and flushed to
    /// the IPC pipe.
    pub fn flush_pipe(&self) {
        self.writer.wait_drained();
    }

    /// Emit the terminal `FLAG_END` `Data` frame closing this stream.
    ///
    /// Calling `finish` is optional: if a producer returns `Ok(())` without
    /// calling it, the runtime emits the terminal `FLAG_END` frame automatically.
    ///
    /// # Errors
    /// Returns [`PluginError::cancelled`] if the IPC writer pipe already closed.
    pub fn finish(self) -> Result<(), PluginError> {
        if self.sent_end.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let end_frame = Frame::new(FrameType::Data, FLAG_END, self.stream_id, Vec::new())
            .map_err(|err| PluginError::internal(err.to_string()))?;
        self.writer
            .send_data(end_frame)
            .map_err(|_| PluginError::cancelled())
    }
}

impl Write for DataWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_chunk(buf)
            .map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err.message))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
