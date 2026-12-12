use super::*;
use crate::frame::{FLAG_END, Frame, FrameType, read_frame};
use crate::protocol::{
    AuthKind, Capability, Delivery, HostHello, PROTOCOL_VERSION, PluginError, PluginHello,
};
use serde_json::json;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Condvar, Mutex};
use std::thread;

struct PipeBuffer {
    bytes: VecDeque<u8>,
    closed: bool,
}

#[derive(Clone)]
struct MemPipe(Arc<(Mutex<PipeBuffer>, Condvar)>);

impl MemPipe {
    fn new() -> Self {
        Self(Arc::new((
            Mutex::new(PipeBuffer {
                bytes: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        )))
    }

    fn close(&self) {
        let (lock, cv) = &*self.0;
        lock.lock().unwrap().closed = true;
        cv.notify_all();
    }
}

impl Read for MemPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.0;
        let mut guard = lock.lock().unwrap();
        while guard.bytes.is_empty() && !guard.closed {
            guard = cv.wait(guard).unwrap();
        }
        let mut n = 0;
        while n < buf.len() {
            let Some(b) = guard.bytes.pop_front() else {
                break;
            };
            buf[n] = b;
            n += 1;
        }
        Ok(n)
    }
}

impl Write for MemPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.0;
        let mut guard = lock.lock().unwrap();
        if guard.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
        }
        guard.bytes.extend(buf);
        cv.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct TestHandler;

impl ProviderHandler for TestHandler {
    fn hello(&self) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: "test".to_owned(),
            display_name: "Test".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            auth_kind: AuthKind::None,
            deliveries: vec![Delivery::Bytes],
            capabilities: vec![Capability::Read],
            fetch_hosts: vec![],
            account_optional: false,
            config_fields: vec![],
            auth_hints: vec![],
        }
    }

    fn handle_request(
        &self,
        _ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        match req.op.as_str() {
            "park_and_write" => Ok(ResponseOutcome::stream(None, |mut writer| {
                writer.write_chunk(&[0xAA_u8; 32])?;
                writer.finish()
            })),
            "echo" => Ok(ResponseOutcome::json(req.params)),
            other => Err(PluginError::not_found(other)),
        }
    }
}

#[test]
fn data_writer_parked_at_zero_credit_wakes_immediately_on_cancel() {
    let mut host_to_plugin = MemPipe::new();
    let plugin_to_host = MemPipe::new();
    let mut host_read = plugin_to_host.clone();
    let plugin_read = host_to_plugin.clone();
    let plugin_write = plugin_to_host.clone();

    let runtime_thread = thread::spawn(move || run_with_io(plugin_read, plugin_write, TestHandler));

    // Handshake with 0 initial window so the streaming write MUST park immediately.
    let host_hello = HostHello {
        protocol: PROTOCOL_VERSION,
        max_data_frame: 16_384,
        initial_window: 0,
    };
    write_frame(
        &mut host_to_plugin,
        &Frame::hello(&serde_json::to_vec(&host_hello).unwrap()).unwrap(),
    )
    .unwrap();
    let hello = read_frame(&mut host_read).unwrap().unwrap();
    assert_eq!(hello.header.frame_type, FrameType::Hello);

    // Start stream that blocks waiting for credit, then cancel it.
    let req = Request {
        op: "park_and_write".to_owned(),
        deadline_ms: 5_000,
        account: None,
        params: json!({}),
    };
    write_frame(
        &mut host_to_plugin,
        &Frame::req(1, serde_json::to_vec(&req).unwrap()).unwrap(),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(30));
    write_frame(&mut host_to_plugin, &Frame::cancel(1)).unwrap();

    let err_frame = read_frame(&mut host_read).unwrap().unwrap();
    assert_eq!(err_frame.header.frame_type, FrameType::Err);
    assert_eq!(err_frame.header.stream_id, 1);
    assert_eq!(err_frame.header.flags, FLAG_END);
    let err: PluginError = serde_json::from_slice(&err_frame.payload).unwrap();
    assert_eq!(err.code, "cancelled");

    // Malformed JSON request returns Err without breaking the connection.
    write_frame(
        &mut host_to_plugin,
        &Frame::req(3, b"{not-json".to_vec()).unwrap(),
    )
    .unwrap();
    let bad_frame = read_frame(&mut host_read).unwrap().unwrap();
    assert_eq!(bad_frame.header.frame_type, FrameType::Err);
    assert_eq!(bad_frame.header.stream_id, 3);

    // Subsequent valid request still succeeds after malformed request.
    let echo = Request {
        op: "echo".to_owned(),
        deadline_ms: 5_000,
        account: None,
        params: json!({"ok": true}),
    };
    write_frame(
        &mut host_to_plugin,
        &Frame::req(5, serde_json::to_vec(&echo).unwrap()).unwrap(),
    )
    .unwrap();
    let ok_frame = read_frame(&mut host_read).unwrap().unwrap();
    assert_eq!(ok_frame.header.frame_type, FrameType::Resp);
    assert_eq!(ok_frame.header.stream_id, 5);
    assert_eq!(
        serde_json::from_slice::<Value>(&ok_frame.payload).unwrap(),
        json!({"ok": true})
    );

    host_to_plugin.close();
    runtime_thread.join().unwrap().unwrap();
}

#[test]
fn handshake_rejects_unsupported_protocol_version() {
    let bad_hello = HostHello {
        protocol: 99,
        max_data_frame: 16_384,
        initial_window: 65_536,
    };
    let mut input = Vec::new();
    Frame::hello(&serde_json::to_vec(&bad_hello).unwrap())
        .unwrap()
        .encode_into(&mut input)
        .unwrap();
    let err = run_with_io(Cursor::new(input), Vec::<u8>::new(), TestHandler).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}
