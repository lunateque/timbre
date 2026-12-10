//! Plugin execution loop, [`ProviderHandler`] trait, and [`RequestCtx`].

use crate::dispatch::{ActiveTable, dispatch_frame, frame_err_to_io};
use crate::frame::{Frame, FrameError, FrameType, MAX_DATA_FRAME, read_frame, write_frame};
use crate::protocol::{
    CredentialsUpdatedPayload, HostHello, PROTOCOL_VERSION, PluginError, PluginHello, Request,
};
use crate::sys::IpcPipes;
use crate::writer::{DataWriter, FrameWriter, StreamState, lock_unpoison};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EPOCH_MS_THRESHOLD: u64 = 1_000_000_000_000;

/// Streaming body closure invoked with a credit-aware [`DataWriter`].
pub type StreamProducer = Box<dyn FnOnce(DataWriter) -> Result<(), PluginError> + Send>;

/// Outcome returned by [`ProviderHandler::handle_request`].
pub enum ResponseOutcome {
    /// Unary JSON response sent in a single terminal `Resp` frame (`FLAG_END`).
    Json(Value),
    /// Streaming response with an optional initial JSON `Resp` frame (`flags = 0`)
    /// followed by credit-controlled `Data` frames.
    Stream {
        /// Optional metadata response emitted before body `Data` frames.
        initial_resp: Option<Value>,
        /// Streaming producer writing body chunks to [`DataWriter`].
        producer: StreamProducer,
    },
}

impl ResponseOutcome {
    /// Construct a unary JSON response outcome.
    pub fn json(value: Value) -> Self {
        Self::Json(value)
    }

    /// Construct a streaming response outcome.
    pub fn stream<F>(initial_resp: Option<Value>, producer: F) -> Self
    where
        F: FnOnce(DataWriter) -> Result<(), PluginError> + Send + 'static,
    {
        Self::Stream {
            initial_resp,
            producer: Box::new(producer),
        }
    }
}

/// Per-request execution context passed to [`ProviderHandler::handle_request`].
pub struct RequestCtx {
    stream_id: u32,
    deadline: Instant,
    deadline_ms: u64,
    stream: Arc<StreamState>,
    writer: FrameWriter,
    active: Arc<Mutex<ActiveTable>>,
    next_plugin_stream_id: Arc<AtomicU32>,
}

impl RequestCtx {
    pub(crate) fn new(
        stream_id: u32,
        deadline_ms: u64,
        stream: Arc<StreamState>,
        writer: FrameWriter,
        active: Arc<Mutex<ActiveTable>>,
        next_plugin_stream_id: Arc<AtomicU32>,
    ) -> Self {
        Self {
            stream_id,
            deadline: compute_deadline(deadline_ms),
            deadline_ms,
            stream,
            writer,
            active,
            next_plugin_stream_id,
        }
    }

    /// Wire stream identifier of the active request.
    pub const fn stream_id(&self) -> u32 {
        self.stream_id
    }

    /// Returns `true` when the host sent `Cancel` for this stream.
    pub fn is_cancelled(&self) -> bool {
        self.stream.is_cancelled()
    }

    /// Monotonic deadline computed from the request's `deadline_ms` field.
    pub const fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Raw `deadline_ms` value sent by the host.
    pub const fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }

    /// Remaining wall budget until [`Self::deadline`] (zero if already elapsed).
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Emit a plugin-initiated `CredentialsUpdated` (`0x0B`) control frame on
    /// the next even stream identifier and await the host's CAS acknowledgement.
    ///
    /// Returns `Ok(true)` when the host persisted the rotated credential, or
    /// `Ok(false)` when a newer generation won the CAS race.
    ///
    /// # Errors
    /// Returns [`PluginError`] if encoding fails, plugin stream ids are
    /// exhausted, the host returns an `Err` frame, or the acknowledgement
    /// times out / the IPC pipe closes.
    pub fn emit_credentials_updated(
        &self,
        account: impl Into<String>,
        generation: u64,
        credential: impl Into<String>,
    ) -> Result<bool, PluginError> {
        let plugin_stream_id = self.next_plugin_stream_id.fetch_add(2, Ordering::Relaxed);
        if plugin_stream_id == 0 || !plugin_stream_id.is_multiple_of(2) {
            return Err(PluginError::unavailable("plugin stream ids exhausted"));
        }
        let payload = CredentialsUpdatedPayload {
            account: account.into(),
            generation,
            credential: credential.into(),
        };
        let bytes = serde_json::to_vec(&payload)
            .map_err(|err| PluginError::internal(format!("encode credentials update: {err}")))?;
        let frame = Frame::credentials_updated(plugin_stream_id, bytes)
            .map_err(|err| PluginError::internal(err.to_string()))?;
        let (tx, rx) = mpsc::sync_channel(1);
        lock_unpoison(&self.active)
            .pending_acks
            .insert(plugin_stream_id, tx);
        if self.writer.send_control(frame).is_err() {
            lock_unpoison(&self.active)
                .pending_acks
                .remove(&plugin_stream_id);
            return Err(PluginError::unavailable("IPC writer closed"));
        }
        let wait = self
            .remaining()
            .clamp(Duration::from_millis(250), Duration::from_secs(10));
        let outcome = rx.recv_timeout(wait);
        lock_unpoison(&self.active)
            .pending_acks
            .remove(&plugin_stream_id);
        match outcome {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(PluginError::unavailable(
                "timed out waiting for host credentials ack",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PluginError::unavailable(
                "IPC connection closed awaiting credentials ack",
            )),
        }
    }
}

/// Trait implemented by every out-of-process `timbre-provider-v1` plugin.
pub trait ProviderHandler: Send + Sync + 'static {
    /// Static descriptor advertised during the `HELLO` handshake.
    fn hello(&self) -> PluginHello;

    /// Handle one host `Req` frame on a dedicated worker thread.
    ///
    /// # Errors
    /// Returning `Err(err)` emits a terminal `Err` frame on this request's stream.
    fn handle_request(
        &self,
        ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError>;
}

/// Run a [`ProviderHandler`] over private [`IpcPipes`] returned by [`crate::init`].
///
/// The dedicated `stdin` reader thread calls `std::process::exit(0)` immediately
/// on `stdin` EOF so a blocked worker thread can never orphan the plugin process.
///
/// # Errors
/// Returns an [`io::Error`] if the handshake fails or a fatal protocol violation
/// occurs before `stdin` EOF.
pub fn run<H: ProviderHandler>(pipes: IpcPipes, handler: H) -> io::Result<()> {
    run_internal(pipes.reader, pipes.writer, handler, true)
}

/// Run a [`ProviderHandler`] over arbitrary [`Read`] / [`Write`] streams without
/// calling `std::process::exit` on EOF (intended for in-process unit tests).
///
/// # Errors
/// Returns an [`io::Error`] if the handshake or framing fails.
pub fn run_with_io<R, W, H>(reader: R, writer: W, handler: H) -> io::Result<()>
where
    R: Read,
    W: Write + Send + 'static,
    H: ProviderHandler,
{
    run_internal(reader, writer, handler, false)
}

fn compute_deadline(deadline_ms: u64) -> Instant {
    let now = Instant::now();
    if deadline_ms >= EPOCH_MS_THRESHOLD {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        return now + Duration::from_millis(deadline_ms.saturating_sub(now_ms));
    }
    now + Duration::from_millis(deadline_ms)
}

fn perform_handshake<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    plugin_hello: &PluginHello,
) -> io::Result<HostHello> {
    let json = serde_json::to_vec(plugin_hello)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let hello_frame =
        Frame::hello(&json).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write_frame(writer, &hello_frame).map_err(frame_err_to_io)?;

    let Some(incoming) = read_frame(reader).map_err(frame_err_to_io)? else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "stdin closed before host HELLO",
        ));
    };
    if incoming.header.frame_type != FrameType::Hello
        || incoming.header.stream_id != 0
        || incoming.header.flags != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "first host frame must be connection-level HELLO",
        ));
    }
    let json_slice = incoming.strip_hello_magic().map_err(frame_err_to_io)?;
    let host_hello: HostHello = serde_json::from_slice(json_slice)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if host_hello.protocol != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported protocol version {}", host_hello.protocol),
        ));
    }
    if host_hello.max_data_frame == 0 || host_hello.max_data_frame > MAX_DATA_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid host max_data_frame {} (expected 1..={MAX_DATA_FRAME})",
                host_hello.max_data_frame
            ),
        ));
    }
    Ok(host_hello)
}

fn run_internal<R, W, H>(
    mut reader: R,
    mut writer_out: W,
    handler: H,
    exit_on_eof: bool,
) -> io::Result<()>
where
    R: Read,
    W: Write + Send + 'static,
    H: ProviderHandler,
{
    let plugin_hello = handler.hello();
    let host_hello = perform_handshake(&mut reader, &mut writer_out, &plugin_hello)?;
    let max_data_frame = usize::try_from(host_hello.max_data_frame).unwrap_or(16_384);
    let initial_window = host_hello.initial_window;

    let (writer, writer_handle) = FrameWriter::spawn(writer_out)?;
    let handler = Arc::new(handler);
    let active = Arc::new(Mutex::new(ActiveTable::new()));
    let next_plugin_stream_id = Arc::new(AtomicU32::new(2));

    let mut worker_handles = Vec::new();
    let mut fatal_err: Option<io::Error> = None;

    loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                if exit_on_eof {
                    std::process::exit(0);
                }
                break;
            }
            Err(FrameError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                ) =>
            {
                if exit_on_eof {
                    std::process::exit(0);
                }
                break;
            }
            Err(err) => {
                fatal_err = Some(frame_err_to_io(err));
                break;
            }
        };

        match dispatch_frame(
            &frame,
            &handler,
            &active,
            &writer,
            &next_plugin_stream_id,
            max_data_frame,
            initial_window,
            exit_on_eof,
            &mut worker_handles,
        ) {
            Ok(true) => break,
            Ok(false) => {}
            Err(err) => {
                fatal_err = Some(err);
                break;
            }
        }
    }

    // Wake every blocked DataWriter and pending host ack before joining workers.
    {
        let mut table = lock_unpoison(&active);
        for stream in table.streams.values() {
            stream.close();
        }
        table.pending_acks.clear();
    }
    for handle in worker_handles {
        let _ = handle.join();
    }
    writer.close();
    let _ = writer_handle.join();

    if let Some(err) = fatal_err {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
