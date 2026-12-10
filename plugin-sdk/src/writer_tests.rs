use super::*;
use crate::frame::read_frame;
use std::io::Cursor;
use std::sync::mpsc;
use std::time::Duration;

struct GatedSink {
    tx: mpsc::Sender<Vec<u8>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl Write for GatedSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.gate;
        let mut open = lock_unpoison(lock);
        while !*open {
            open = wait_unpoison(cv, open);
        }
        drop(open);
        let _ = self.tx.send(buf.to_vec());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn control_frames_strictly_preempt_queued_data_frames() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (tx, rx) = mpsc::channel();
    let (writer, handle) = FrameWriter::spawn(GatedSink {
        tx,
        gate: Arc::clone(&gate),
    })
    .unwrap();

    writer
        .send_data(Frame::data(1, 0, b"first".to_vec()).unwrap())
        .unwrap();
    thread::sleep(Duration::from_millis(20));

    writer
        .send_data(Frame::data(1, 0, b"second".to_vec()).unwrap())
        .unwrap();
    writer
        .send_data(Frame::data(1, 0, b"third".to_vec()).unwrap())
        .unwrap();
    writer.send_control(Frame::pong(99)).unwrap();
    writer.close();

    {
        let (lock, cv) = &*gate;
        *lock_unpoison(lock) = true;
        cv.notify_all();
    }
    handle.join().unwrap();

    let mut all_bytes = Vec::new();
    while let Ok(chunk) = rx.try_recv() {
        all_bytes.extend_from_slice(&chunk);
    }
    let mut cursor = Cursor::new(all_bytes);
    let f1 = read_frame(&mut cursor).unwrap().unwrap();
    let f2 = read_frame(&mut cursor).unwrap().unwrap();
    let f3 = read_frame(&mut cursor).unwrap().unwrap();
    let f4 = read_frame(&mut cursor).unwrap().unwrap();
    assert_eq!(f1.header.frame_type, FrameType::Data);
    assert_eq!(f1.payload, b"first");
    assert_eq!(f2.header.frame_type, FrameType::Pong);
    assert_eq!(f2.decode_nonce().unwrap(), 99);
    assert_eq!(f3.header.frame_type, FrameType::Data);
    assert_eq!(f3.payload, b"second");
    assert_eq!(f4.header.frame_type, FrameType::Data);
    assert_eq!(f4.payload, b"third");
}

#[test]
fn stream_error_purges_unsent_data_for_same_stream_only() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (tx, rx) = mpsc::channel();
    let (writer, handle) = FrameWriter::spawn(GatedSink {
        tx,
        gate: Arc::clone(&gate),
    })
    .unwrap();

    writer
        .send_data(Frame::data(3, 0, b"hold".to_vec()).unwrap())
        .unwrap();
    thread::sleep(Duration::from_millis(20));

    writer
        .send_data(Frame::data(1, 0, b"stale".to_vec()).unwrap())
        .unwrap();
    writer
        .send_data(Frame::data(3, 0, b"keep".to_vec()).unwrap())
        .unwrap();
    writer
        .send_stream_error(1, &PluginError::internal("boom"))
        .unwrap();
    writer.close();

    {
        let (lock, cv) = &*gate;
        *lock_unpoison(lock) = true;
        cv.notify_all();
    }
    handle.join().unwrap();

    let mut all_bytes = Vec::new();
    while let Ok(chunk) = rx.try_recv() {
        all_bytes.extend_from_slice(&chunk);
    }
    let mut cursor = Cursor::new(all_bytes);
    let f1 = read_frame(&mut cursor).unwrap().unwrap();
    let f2 = read_frame(&mut cursor).unwrap().unwrap();
    let f3 = read_frame(&mut cursor).unwrap().unwrap();
    assert!(read_frame(&mut cursor).unwrap().is_none());
    assert_eq!(f1.header.stream_id, 3);
    assert_eq!(f2.header.frame_type, FrameType::Err);
    assert_eq!(f2.header.stream_id, 1);
    assert_eq!(f3.header.frame_type, FrameType::Data);
    assert_eq!(f3.header.stream_id, 3);
    assert_eq!(f3.payload, b"keep");
}
