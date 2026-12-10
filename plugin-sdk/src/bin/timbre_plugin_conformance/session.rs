//! Subprocess stdio frame driver with timeout-bounded frame reading and
//! captured `stderr` inspection for `timbre-plugin-conformance`.

use crate::args::CliOptions;
use serde_json::{Value, json};
use std::io::Read;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use timbre_provider_sdk::{
    AccountContext, Frame, FrameError, FrameType, HELLO_MAGIC, HostHello, PluginHello, read_frame,
    spawn, write_frame,
};

const MAX_STDERR_CAPTURE: usize = 512 * 1024;

pub(crate) enum RpcOutcome {
    Resp(Value, String),
    Err(Value, String),
}

pub(crate) struct PluginSession {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Result<Frame, FrameError>>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    next_stream_id: u32,
}

impl PluginSession {
    pub(crate) fn launch(opts: &CliOptions) -> Result<Self, String> {
        let mut cmd = Command::new(&opts.binary);
        cmd.args(&opts.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        let mut child = spawn(&mut cmd).map_err(|e| format!("failed to spawn plugin: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "plugin stdin unavailable".to_owned())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "plugin stdout unavailable".to_owned())?;
        let stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            loop {
                match read_frame(&mut stdout) {
                    Ok(Some(frame)) => {
                        if tx.send(Ok(frame)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        });

        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        if let Some(mut err_pipe) = stderr {
            let sink = Arc::clone(&stderr_buf);
            thread::spawn(move || {
                let mut tmp = [0_u8; 4096];
                while let Ok(n) = err_pipe.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    let mut guard = sink.lock().unwrap_or_else(PoisonError::into_inner);
                    let avail = MAX_STDERR_CAPTURE.saturating_sub(guard.len());
                    if avail > 0 {
                        let take = n.min(avail);
                        if let Some(slice) = tmp.get(..take) {
                            guard.extend_from_slice(slice);
                        }
                    }
                }
            });
        }

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            stderr_buf,
            next_stream_id: 1,
        })
    }

    pub(crate) fn alloc_stream_id(&mut self) -> u32 {
        let id = self.next_stream_id;
        self.next_stream_id = self.next_stream_id.saturating_add(2);
        id
    }

    pub(crate) fn send(&mut self, frame: &Frame) -> Result<(), String> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("plugin stdin already closed".to_owned());
        };
        write_frame(stdin, frame).map_err(|e| format!("failed to write frame: {e}"))
    }

    pub(crate) fn recv(&self, timeout: Duration) -> Result<Frame, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(frame)) => Ok(frame),
            Ok(Err(err)) => Err(format!("invalid wire frame from plugin: {err}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("timed out waiting for plugin frame".to_owned())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("plugin closed stdout unexpectedly".to_owned())
            }
        }
    }

    pub(crate) fn handshake(
        &mut self,
        protocol_version: u32,
        timeout: Duration,
    ) -> Result<PluginHello, String> {
        let host = HostHello {
            protocol: protocol_version,
            max_data_frame: 16_384,
            initial_window: 262_144,
        };
        let encoded = serde_json::to_vec(&host).map_err(|e| format!("encode host hello: {e}"))?;
        let frame = Frame::hello(&encoded).map_err(|e| format!("build hello: {e}"))?;
        self.send(&frame)?;

        let reply = self.recv(timeout)?;
        if reply.header.frame_type != FrameType::Hello || reply.header.stream_id != 0 {
            return Err(format!(
                "expected HELLO on stream 0, got {:?} on stream {}",
                reply.header.frame_type, reply.header.stream_id
            ));
        }
        let Some(json_bytes) = reply.payload.strip_prefix(HELLO_MAGIC) else {
            return Err("plugin HELLO missing TPV1 magic prefix".to_owned());
        };
        serde_json::from_slice::<PluginHello>(json_bytes)
            .map_err(|e| format!("invalid PluginHello JSON: {e}"))
    }

    pub(crate) fn send_req(
        &mut self,
        stream_id: u32,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
        deadline: Duration,
    ) -> Result<(), String> {
        let deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(5_000);
        let mut env = json!({
            "op": op,
            "deadline_ms": deadline_ms,
            "params": params,
        });
        if let Some(acct) = account
            && let Some(obj) = env.as_object_mut()
            && let Ok(val) = serde_json::to_value(acct)
        {
            obj.insert("account".to_owned(), val);
        }
        let bytes = serde_json::to_vec(&env).map_err(|e| format!("encode REQ: {e}"))?;
        let frame = Frame::req(stream_id, bytes).map_err(|e| format!("build REQ: {e}"))?;
        self.send(&frame)
    }

    pub(crate) fn rpc(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
        timeout: Duration,
    ) -> Result<RpcOutcome, String> {
        let sid = self.alloc_stream_id();
        self.send_req(sid, op, account, params, timeout)?;
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!("timed out waiting for `{op}` response"));
            }
            let frame = self.recv(rem)?;
            if frame.header.stream_id != sid {
                continue;
            }
            let raw = String::from_utf8_lossy(&frame.payload).into_owned();
            match frame.header.frame_type {
                FrameType::Resp => {
                    let val: Value = serde_json::from_slice(&frame.payload)
                        .map_err(|e| format!("invalid RESP JSON for `{op}`: {e}"))?;
                    return Ok(RpcOutcome::Resp(val, raw));
                }
                FrameType::Err => {
                    let val: Value = serde_json::from_slice(&frame.payload)
                        .map_err(|e| format!("invalid ERR JSON for `{op}`: {e}"))?;
                    return Ok(RpcOutcome::Err(val, raw));
                }
                other => return Err(format!("unexpected frame {other:?} for unary `{op}`")),
            }
        }
    }

    pub(crate) fn stderr_text(&self) -> String {
        let guard = self
            .stderr_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&guard).into_owned()
    }

    pub(crate) fn close_stdin_and_wait(&mut self, timeout: Duration) -> Result<(), String> {
        self.stdin.take();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(err) => return Err(format!("wait failed: {err}")),
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Err(format!(
            "plugin did not exit within {} ms after stdin EOF",
            timeout.as_millis()
        ))
    }
}

impl Drop for PluginSession {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
