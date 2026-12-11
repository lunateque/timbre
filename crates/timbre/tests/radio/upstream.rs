//! A loopback stand-in for an ICY streaming server: `/live` streams synthetic audio
//! with ICY metadata interleaved every `METAINT` bytes (`/flaky` the same,
//! breaking its first connection early); `/station.pls`,
//! `/station.m3u` and `/hls.m3u8` serve playlists pointing at it.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

pub(crate) const METAINT: usize = 512;
pub(crate) const FLAKY_BYTES: u64 = 4096;
pub(crate) const TITLE: &str = "Synthetic Tone - Test Signal";

/// Audio byte at stream position `pos`; not periodic over any short window,
/// so a slice can be located in a longer capture by its first bytes.
pub(crate) fn audio_byte(pos: u64) -> u8 {
    let mixed = pos.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) ^ pos;
    mixed.to_le_bytes()[3]
}

#[derive(Default)]
pub(crate) struct Counters {
    /// `/live` connections accepted.
    pub(crate) live_accepted: AtomicUsize,
    /// `/live` connections still open.
    pub(crate) live_open: AtomicUsize,
    /// `/live` requests that carried `Icy-MetaData: 1`.
    pub(crate) asked_for_metadata: AtomicUsize,
    /// Playlist requests served.
    pub(crate) playlists: AtomicUsize,
}

pub(crate) struct FakeStation {
    pub(crate) port: u16,
    pub(crate) counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
}

impl Drop for FakeStation {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl FakeStation {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let counters = Arc::new(Counters::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_counters, thread_stop) = (Arc::clone(&counters), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let counters = Arc::clone(&thread_counters);
                        let stop = Arc::clone(&thread_stop);
                        std::thread::spawn(move || serve(stream, port, &counters, &stop));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Self {
            port,
            counters,
            stop,
        }
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn read_head(stream: &mut TcpStream) -> String {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&head).into_owned()
}

fn serve(mut stream: TcpStream, port: u16, counters: &Counters, stop: &AtomicBool) {
    let head = read_head(&mut stream);
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let (content_type, body) = match path.as_str() {
        "/live" => return stream_live(stream, &head, counters, stop, None),
        "/flaky" => {
            // The first connection breaks after `FLAKY_BYTES` of audio.
            let first = counters.live_accepted.load(Ordering::SeqCst) == 0;
            let limit = first.then_some(FLAKY_BYTES);
            return stream_live(stream, &head, counters, stop, limit);
        }
        "/station.pls" => (
            "audio/x-scpls",
            format!(
                "[playlist]\r\nNumberOfEntries=1\r\nFile1=http://127.0.0.1:{port}/live\r\nTitle1=Test\r\nLength1=-1\r\nVersion=2\r\n"
            ),
        ),
        "/station.m3u" => (
            "audio/x-mpegurl",
            format!("#EXTM3U\n#EXTINF:-1,Test\nhttp://127.0.0.1:{port}/station.pls\n"),
        ),
        "/hls.m3u8" => (
            "application/x-mpegurl",
            "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nseg1.aac\n".to_owned(),
        ),
        _ => {
            let _ = stream.write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            return;
        }
    };
    counters.playlists.fetch_add(1, Ordering::SeqCst);
    let response = format!(
        "HTTP/1.0 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn metadata_block(index: u64) -> Vec<u8> {
    // Every third block is empty, as servers send when the title is unchanged.
    if index % 3 == 2 {
        return vec![0];
    }
    let text = format!("StreamTitle='{TITLE}';StreamUrl='';");
    let padded = text.len().div_ceil(16) * 16;
    let mut block = vec![u8::try_from(padded / 16).unwrap()];
    block.extend_from_slice(text.as_bytes());
    block.resize(1 + padded, 0);
    block
}

fn stream_live(
    mut stream: TcpStream,
    head: &str,
    counters: &Counters,
    stop: &AtomicBool,
    limit: Option<u64>,
) {
    counters.live_accepted.fetch_add(1, Ordering::SeqCst);
    counters.live_open.fetch_add(1, Ordering::SeqCst);
    let wants_metadata = head
        .lines()
        .any(|line| line.eq_ignore_ascii_case("icy-metadata: 1"));
    if wants_metadata {
        counters.asked_for_metadata.fetch_add(1, Ordering::SeqCst);
    }
    let mut response = String::from("HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\n");
    if wants_metadata {
        let _ = write!(response, "icy-metaint: {METAINT}\r\n");
    }
    response.push_str("icy-name: Loopback\r\n\r\n");
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    if stream.write_all(response.as_bytes()).is_ok() {
        let frame_len = u64::try_from(METAINT).unwrap();
        let mut pos = 0_u64;
        let mut index = 0_u64;
        while !stop.load(Ordering::Acquire) && limit.is_none_or(|limit| pos < limit) {
            let mut frame: Vec<u8> = (pos..pos + frame_len).map(audio_byte).collect();
            pos += frame_len;
            if wants_metadata {
                frame.extend_from_slice(&metadata_block(index));
                index += 1;
            }
            if stream.write_all(&frame).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    counters.live_open.fetch_sub(1, Ordering::SeqCst);
}
