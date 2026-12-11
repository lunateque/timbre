//! `provider-fixture` driver shared by the integration tests.

#![allow(dead_code, reason = "each test binary uses a different subset")]

use serde_json::Value;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use timbre_provider_sdk::{
    AccountContext, FLAG_END, Frame, FrameType, HostHello, MAX_DATA_FRAME, PROTOCOL_VERSION,
    PluginHello, Request, read_frame, write_frame,
};

pub(crate) struct FixtureHarness {
    pub(crate) child: Child,
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) hello: PluginHello,
}

impl FixtureHarness {
    pub(crate) fn spawn(initial_window: u32) -> Self {
        Self::spawn_with_env(initial_window, &[])
    }

    pub(crate) fn spawn_with_env(initial_window: u32, env: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_provider-fixture"))
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn provider-fixture");

        let mut stdin = child.stdin.take().expect("child stdin");
        let mut stdout = child.stdout.take().expect("child stdout");

        let host_hello = HostHello {
            protocol: PROTOCOL_VERSION,
            max_data_frame: MAX_DATA_FRAME,
            initial_window,
        };
        let hello_bytes = serde_json::to_vec(&host_hello).unwrap();
        write_frame(&mut stdin, &Frame::hello(&hello_bytes).unwrap()).unwrap();

        let plugin_frame = read_frame(&mut stdout).unwrap().expect("plugin HELLO");
        assert_eq!(plugin_frame.header.frame_type, FrameType::Hello);
        assert_eq!(plugin_frame.header.stream_id, 0);
        assert_eq!(plugin_frame.header.flags, 0);
        let json_slice = plugin_frame.strip_hello_magic().unwrap();
        let hello: PluginHello = serde_json::from_slice(json_slice).unwrap();

        Self {
            child,
            stdin,
            stdout,
            hello,
        }
    }

    pub(crate) fn send_req(
        &mut self,
        stream_id: u32,
        op: &str,
        params: Value,
        account: Option<AccountContext>,
    ) {
        let req = Request {
            op: op.to_owned(),
            deadline_ms: 10_000,
            account,
            params,
        };
        let bytes = serde_json::to_vec(&req).unwrap();
        write_frame(&mut self.stdin, &Frame::req(stream_id, bytes).unwrap()).unwrap();
    }

    pub(crate) fn recv_frame(&mut self) -> Option<Frame> {
        read_frame(&mut self.stdout).unwrap()
    }

    pub(crate) fn call_json(&mut self, stream_id: u32, op: &str, params: Value) -> Value {
        self.send_req(stream_id, op, params, None);
        let frame = self.recv_frame().expect("response frame");
        assert_eq!(frame.header.frame_type, FrameType::Resp);
        assert_eq!(frame.header.stream_id, stream_id);
        assert_eq!(frame.header.flags, FLAG_END);
        serde_json::from_slice(&frame.payload).unwrap()
    }
}
