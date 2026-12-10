//! Incoming frame dispatcher and per-request worker thread execution.

use crate::frame::{FLAG_END, Frame, FrameError, FrameType};
use crate::protocol::{GoAwayPayload, PluginError, Request};
use crate::runtime::{ProviderHandler, RequestCtx, ResponseOutcome};
use crate::writer::{DataWriter, FrameWriter, StreamState, lock_unpoison};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

const MAX_CONCURRENT_REQUESTS: usize = 128;

pub(crate) type HostAckSender = mpsc::SyncSender<Result<bool, PluginError>>;

pub(crate) struct ActiveTable {
    pub(crate) streams: HashMap<u32, Arc<StreamState>>,
    pub(crate) pending_acks: HashMap<u32, HostAckSender>,
    pub(crate) draining: bool,
}

impl ActiveTable {
    pub(crate) fn new() -> Self {
        Self {
            streams: HashMap::new(),
            pending_acks: HashMap::new(),
            draining: false,
        }
    }
}

struct StreamGuard {
    stream_id: u32,
    active: Arc<Mutex<ActiveTable>>,
    writer: FrameWriter,
    exit_on_eof: bool,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let should_finish = {
            let mut table = lock_unpoison(&self.active);
            table.streams.remove(&self.stream_id);
            table.draining && table.streams.is_empty()
        };
        if should_finish {
            if self.exit_on_eof {
                self.writer.close_and_exit_when_drained();
            } else {
                self.writer.close();
            }
        }
    }
}

pub(crate) fn frame_err_to_io(err: FrameError) -> io::Error {
    match err {
        FrameError::Io(io_err) => io_err,
        other => io::Error::new(io::ErrorKind::InvalidData, other),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal frame dispatcher keeps runtime loop explicit without global state"
)]
pub(crate) fn dispatch_frame<H: ProviderHandler>(
    frame: &Frame,
    handler: &Arc<H>,
    active: &Arc<Mutex<ActiveTable>>,
    writer: &FrameWriter,
    next_plugin_stream_id: &Arc<AtomicU32>,
    max_data_frame: usize,
    initial_window: u32,
    exit_on_eof: bool,
    worker_handles: &mut Vec<JoinHandle<()>>,
) -> io::Result<bool> {
    match frame.header.frame_type {
        FrameType::Ping => {
            if frame.header.stream_id != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "PING must use stream_id 0",
                ));
            }
            let nonce = frame.decode_nonce().map_err(frame_err_to_io)?;
            let _ = writer.send_control(Frame::pong(nonce));
            Ok(false)
        }
        FrameType::Pong => Ok(false),
        FrameType::Window => {
            let increment = frame.decode_window().map_err(frame_err_to_io)?;
            let maybe_stream = lock_unpoison(active)
                .streams
                .get(&frame.header.stream_id)
                .cloned();
            if let Some(stream) = maybe_stream {
                stream.add_credit(increment);
            }
            Ok(false)
        }
        FrameType::Cancel => {
            if !frame.payload.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "CANCEL payload must be empty",
                ));
            }
            let maybe_stream = lock_unpoison(active)
                .streams
                .get(&frame.header.stream_id)
                .cloned();
            if let Some(stream) = maybe_stream {
                stream.cancel();
            }
            Ok(false)
        }
        FrameType::GoAway => {
            if !frame.payload.is_empty() {
                let _: Result<GoAwayPayload, _> = serde_json::from_slice(&frame.payload);
            }
            let empty = {
                let mut table = lock_unpoison(active);
                table.draining = true;
                table.streams.is_empty()
            };
            Ok(empty)
        }
        FrameType::Resp | FrameType::Err
            if frame.header.stream_id != 0 && frame.header.stream_id.is_multiple_of(2) =>
        {
            resolve_host_ack(active, frame);
            Ok(false)
        }
        FrameType::Req => {
            let stream_id = frame.header.stream_id;
            if stream_id == 0 || stream_id.is_multiple_of(2) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "REQ must use an odd non-zero stream_id",
                ));
            }
            let req: Request = match serde_json::from_slice(&frame.payload) {
                Ok(req) => req,
                Err(err) => {
                    let _ = writer.send_stream_error(
                        stream_id,
                        &PluginError::invalid_request(format!("malformed request JSON: {err}")),
                    );
                    return Ok(false);
                }
            };
            spawn_request_worker(
                stream_id,
                req,
                handler,
                active,
                writer,
                next_plugin_stream_id,
                max_data_frame,
                initial_window,
                exit_on_eof,
                worker_handles,
            );
            Ok(false)
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected host frame {other:?}"),
        )),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal worker spawner passes explicit runtime dependencies without global state"
)]
fn spawn_request_worker<H: ProviderHandler>(
    stream_id: u32,
    req: Request,
    handler: &Arc<H>,
    active: &Arc<Mutex<ActiveTable>>,
    writer: &FrameWriter,
    next_plugin_stream_id: &Arc<AtomicU32>,
    max_data_frame: usize,
    initial_window: u32,
    exit_on_eof: bool,
    worker_handles: &mut Vec<JoinHandle<()>>,
) {
    let stream_state = Arc::new(StreamState::new(initial_window));
    {
        let mut table = lock_unpoison(active);
        if table.draining {
            let _ = writer.send_stream_error(
                stream_id,
                &PluginError::new("shutting_down", "plugin is draining", true).with_status(503),
            );
            return;
        }
        if table.streams.len() >= MAX_CONCURRENT_REQUESTS {
            let _ = writer.send_stream_error(
                stream_id,
                &PluginError::unavailable("too many concurrent requests"),
            );
            return;
        }
        if table.streams.contains_key(&stream_id) {
            let _ = writer.send_stream_error(
                stream_id,
                &PluginError::invalid_request("duplicate active stream_id"),
            );
            return;
        }
        table.streams.insert(stream_id, Arc::clone(&stream_state));
    }

    let task_handler = Arc::clone(handler);
    let worker_active = Arc::clone(active);
    let worker_writer = writer.clone();
    let plugin_stream_ids = Arc::clone(next_plugin_stream_id);
    let spawn_res = thread::Builder::new()
        .name(format!("req-{stream_id}"))
        .spawn(move || {
            let _guard = StreamGuard {
                stream_id,
                active: Arc::clone(&worker_active),
                writer: worker_writer.clone(),
                exit_on_eof,
            };
            execute_request(
                stream_id,
                req,
                &task_handler,
                &stream_state,
                &worker_writer,
                worker_active,
                plugin_stream_ids,
                max_data_frame,
            );
        });

    match spawn_res {
        Ok(handle) => {
            worker_handles.retain(|h| !h.is_finished());
            worker_handles.push(handle);
        }
        Err(err) => {
            lock_unpoison(active).streams.remove(&stream_id);
            let _ = writer.send_stream_error(
                stream_id,
                &PluginError::unavailable(format!("failed to spawn worker: {err}")),
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal request executor keeps explicit runtime dependencies without globals"
)]
fn execute_request<H: ProviderHandler>(
    stream_id: u32,
    req: Request,
    handler: &Arc<H>,
    stream_state: &Arc<StreamState>,
    writer: &FrameWriter,
    active: Arc<Mutex<ActiveTable>>,
    next_plugin_stream_id: Arc<AtomicU32>,
    max_data_frame: usize,
) {
    let ctx = RequestCtx::new(
        stream_id,
        req.deadline_ms,
        Arc::clone(stream_state),
        writer.clone(),
        active,
        next_plugin_stream_id,
    );
    match handler.handle_request(&ctx, req) {
        Ok(ResponseOutcome::Json(value)) => send_json_resp(writer, stream_id, FLAG_END, &value),
        Ok(ResponseOutcome::Stream {
            initial_resp,
            producer,
        }) => {
            if let Some(value) = initial_resp
                && !send_json_resp_ok(writer, stream_id, 0, &value)
            {
                return;
            }
            let sent_end = Arc::new(AtomicBool::new(false));
            let data_writer = DataWriter::new(
                stream_id,
                max_data_frame,
                Arc::clone(stream_state),
                writer.clone(),
                Arc::clone(&sent_end),
            );
            match producer(data_writer) {
                Ok(()) => {
                    if !sent_end.swap(true, Ordering::AcqRel)
                        && let Ok(end_frame) = Frame::data(stream_id, FLAG_END, Vec::new())
                    {
                        let _ = writer.send_data(end_frame);
                    }
                }
                Err(err) => {
                    let _ = writer.send_stream_error(stream_id, &err);
                }
            }
        }
        Err(err) => {
            let _ = writer.send_stream_error(stream_id, &err);
        }
    }
}

fn send_json_resp(writer: &FrameWriter, stream_id: u32, flags: u8, value: &serde_json::Value) {
    let _ = send_json_resp_ok(writer, stream_id, flags, value);
}

fn send_json_resp_ok(
    writer: &FrameWriter,
    stream_id: u32,
    flags: u8,
    value: &serde_json::Value,
) -> bool {
    let bytes = match serde_json::to_vec(value) {
        Ok(b) => b,
        Err(err) => {
            let _ = writer.send_stream_error(
                stream_id,
                &PluginError::internal(format!("encode response JSON: {err}")),
            );
            return false;
        }
    };
    match Frame::resp(stream_id, flags, bytes) {
        Ok(frame) => writer.send_control(frame).is_ok(),
        Err(err) => {
            let _ = writer.send_stream_error(stream_id, &PluginError::internal(err.to_string()));
            false
        }
    }
}

#[derive(Deserialize)]
struct CredentialsAck {
    accepted: bool,
}

fn resolve_host_ack(active: &Arc<Mutex<ActiveTable>>, frame: &Frame) {
    let waiter = lock_unpoison(active)
        .pending_acks
        .remove(&frame.header.stream_id);
    let Some(tx) = waiter else {
        return;
    };
    let outcome = match frame.header.frame_type {
        FrameType::Resp => serde_json::from_slice::<CredentialsAck>(&frame.payload)
            .map(|ack| ack.accepted)
            .map_err(|_| PluginError::internal("malformed host credentials ack")),
        FrameType::Err => {
            let err = serde_json::from_slice::<PluginError>(&frame.payload)
                .unwrap_or_else(|_| PluginError::unavailable("host rejected credentials update"));
            Err(err)
        }
        _ => return,
    };
    let _ = tx.send(outcome);
}
