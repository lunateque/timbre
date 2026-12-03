//! Pure-Rust audio fixture generators and signal-analysis helpers for codec tests.

pub(crate) mod m4a;

use std::f64::consts::PI;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use opus_pure::{Application, MAX_PACKET_BYTES, OpusEncoder};
use rusty_aac::{AacEncoder, AacEncoderConfig, AdtsHeader, write_adts_header};
use timbre_edge_codec::ogg::{OggOpusMuxer, PACKET_SAMPLES_48K};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Auto-cleaned temporary audio file for pipeline tests.
pub(crate) struct TempAudio {
    path: PathBuf,
}

impl TempAudio {
    pub(crate) fn write(ext: &str, bytes: &[u8]) -> std::io::Result<Self> {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("timbre_codec_test_{pid}_{id}.{ext}"));
        let mut f = File::create(&path)?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(Self { path })
    }

    pub(crate) fn open(&self) -> std::io::Result<File> {
        File::open(&self.path)
    }
}

impl Drop for TempAudio {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Generate interleaved sine PCM (`channels` in 1..=2).
pub(crate) fn sine_pcm(
    freq_hz: f64,
    sample_rate: u32,
    channels: u8,
    frames: usize,
    amp: f64,
) -> Vec<f32> {
    let ch = usize::from(channels);
    let mut out = Vec::with_capacity(frames * ch);
    let sr = f64::from(sample_rate);
    for i in 0..frames {
        let t = f64::from(u32::try_from(i).unwrap_or(0)) / sr;
        let v = to_f32((2.0 * PI * freq_hz * t).sin() * amp);
        for c in 0..ch {
            let phase_shift = if c == 0 {
                v
            } else {
                to_f32((2.0 * PI * freq_hz * t + 0.3).sin() * amp)
            };
            out.push(phase_shift);
        }
    }
    out
}

/// Generate a two-tone clip (`f1` for `split_frame` frames, then `f2` for the rest).
pub(crate) fn two_tone_pcm(
    f1_hz: f64,
    f2_hz: f64,
    sample_rate: u32,
    channels: u8,
    total_frames: usize,
    split_frame: usize,
) -> Vec<f32> {
    let ch = usize::from(channels);
    let mut out = Vec::with_capacity(total_frames * ch);
    let sr = f64::from(sample_rate);
    for i in 0..total_frames {
        let freq = if i < split_frame { f1_hz } else { f2_hz };
        let t = f64::from(u32::try_from(i).unwrap_or(0)) / sr;
        let v = to_f32((2.0 * PI * freq * t).sin() * 0.6);
        for _ in 0..ch {
            out.push(v);
        }
    }
    out
}

/// Build a 16-bit PCM WAV file with optional overridden `data` byte length (for lying-header tests).
pub(crate) fn make_wav(
    sample_rate: u32,
    channels: u16,
    pcm: &[f32],
    declared_data_bytes: Option<u32>,
) -> Vec<u8> {
    let mut data = Vec::with_capacity(pcm.len() * 2);
    for &s in pcm {
        let scaled = (f64::from(s.clamp(-1.0, 1.0)) * 32767.0).round();
        let sample = to_i16(scaled);
        data.extend_from_slice(&sample.to_le_bytes());
    }
    let data_len = declared_data_bytes.unwrap_or_else(|| u32::try_from(data.len()).unwrap_or(0));
    let riff_size = 36u32.saturating_add(data_len);
    let block_align = channels.saturating_mul(2);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));

    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// Build a valid verbatim 16-bit FLAC file (supported by Symphonia with exact seeking).
pub(crate) fn make_flac(sample_rate: u32, channels: u8, pcm: &[f32]) -> Vec<u8> {
    let ch = usize::from(channels);
    let total_frames = pcm.len() / ch.max(1);
    let block_size: usize = 1024;
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // STREAMINFO metadata block (last = 1, type = 0, len = 34).
    out.push(0x80);
    out.extend_from_slice(&[0, 0, 34]);
    let bs_u16 = u16::try_from(block_size).unwrap_or(1024);
    out.extend_from_slice(&bs_u16.to_be_bytes()); // min block size
    out.extend_from_slice(&bs_u16.to_be_bytes()); // max block size
    out.extend_from_slice(&[0, 0, 0]); // min frame size (unknown)
    out.extend_from_slice(&[0, 0, 0]); // max frame size (unknown)

    // 20-bit sample_rate | 3-bit (channels-1) | 5-bit (bps-1=15) | 36-bit total_samples
    let total_u64 = u64::try_from(total_frames).unwrap_or(0);
    let packed: u64 = (u64::from(sample_rate) << 44)
        | (u64::from(channels.saturating_sub(1)) << 41)
        | (15u64 << 36)
        | (total_u64 & 0x000F_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // MD5 (0 = unset)

    let mut frame_num = 0u32;
    let mut pos = 0usize;
    while pos < total_frames {
        let cur_bs = (total_frames - pos).min(block_size);
        let frame_start = out.len();
        // Sync 0xFFF8 (fixed blocksize strategy = 0).
        out.extend_from_slice(&[0xFF, 0xF8]);
        let bs_code: u8 = if cur_bs == 1024 { 0x0A } else { 0x07 }; // 0x0A=1024, 0x07=16-bit explicit-1
        let sr_code: u8 = match sample_rate {
            44_100 => 0x09,
            48_000 => 0x0A,
            _ => 0x0C, // 16-bit explicit in Hz
        };
        out.push((bs_code << 4) | sr_code);
        let ch_code = channels.saturating_sub(1);
        out.push((ch_code << 4) | (0x04 << 1)); // 16-bit sample size
        write_utf8_u32(frame_num, &mut out);
        if bs_code == 0x07 {
            let bs_minus_1 = u16::try_from(cur_bs.saturating_sub(1)).unwrap_or(0);
            out.extend_from_slice(&bs_minus_1.to_be_bytes());
        }
        if sr_code == 0x0C {
            let sr_u16 = u16::try_from(sample_rate).unwrap_or(48_000);
            out.extend_from_slice(&sr_u16.to_be_bytes());
        }
        let header_crc = crc8_flac(out.get(frame_start..).unwrap_or(&[]));
        out.push(header_crc);

        // Subframes: verbatim (000001_0 = 0x02) -> byte-aligned 16-bit big-endian samples.
        for c in 0..ch {
            out.push(0x02);
            for i in 0..cur_bs {
                let s = pcm.get((pos + i) * ch + c).copied().unwrap_or(0.0);
                let v = to_i16((f64::from(s.clamp(-1.0, 1.0)) * 32767.0).round());
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
        let frame_crc = crc16_flac(out.get(frame_start..).unwrap_or(&[]));
        out.extend_from_slice(&frame_crc.to_be_bytes());
        pos += cur_bs;
        frame_num += 1;
    }
    out
}

/// Build an Ogg Opus file from 48 kHz PCM using `opus-pure` + our `OggOpusMuxer`.
pub(crate) fn make_ogg_opus(channels: u8, pcm_48k: &[f32], bitrate_kbps: u32) -> Vec<u8> {
    let ch = usize::from(channels);
    let Ok(mut enc) = OpusEncoder::new(48_000, ch, Application::Audio) else {
        return Vec::new();
    };
    enc.bitrate_bps = i32::try_from(bitrate_kbps * 1000).unwrap_or(128_000);
    let pre_skip = u16::try_from(enc.lookahead()).unwrap_or(312);
    let mut bytes = Vec::new();
    let mut muxer = OggOpusMuxer::new(channels, pre_skip, 48_000, 0x1234_5678, &mut bytes);

    let input_frames = pcm_48k.len() / ch.max(1);
    let mut padded = pcm_48k.to_vec();
    padded.resize(padded.len() + usize::from(pre_skip) * ch, 0.0);
    let block = 960 * ch;
    let rem = padded.len() % block;
    if rem != 0 {
        padded.resize(padded.len() + (block - rem), 0.0);
    }
    let mut pkt = vec![0u8; MAX_PACKET_BYTES];
    for chunk in padded.chunks_exact(block) {
        if let Ok(n) = enc.encode(chunk, 960, &mut pkt)
            && let Some(raw) = pkt.get(..n)
        {
            let _ = muxer.push_packet(raw, PACKET_SAMPLES_48K, &mut bytes);
        }
    }
    let final_granule = u64::try_from(input_frames)
        .unwrap_or(0)
        .saturating_add(u64::from(pre_skip));
    muxer.finish(final_granule, &mut bytes);
    bytes
}

/// Build a raw ADTS `.aac` file from interleaved PCM.
pub(crate) fn make_adts_aac(
    sample_rate: u32,
    channels: u8,
    pcm: &[f32],
    bitrate_kbps: u32,
) -> Vec<u8> {
    let mut enc = AacEncoder::new(AacEncoderConfig {
        bitrate_bps: bitrate_kbps * 1000,
        ..Default::default()
    });
    enc.set_streaming(true);
    let _ = enc.push_pcm(pcm, u16::from(channels), sample_rate);
    enc.finish();
    let mut out = Vec::new();
    while let Ok(pkt) = enc.next_packet() {
        let hdr = write_adts_header(&AdtsHeader {
            object_type: 2,
            sample_rate,
            channels: u16::from(channels),
            frame_length: pkt.data.len() + 7,
            header_len: 7,
        });
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&pkt.data);
    }
    out
}

/// Goertzel DFT bin magnitude at `target_hz` on mono channel 0 of interleaved PCM.
pub(crate) fn goertzel_magnitude(
    pcm: &[f32],
    channels: usize,
    sample_rate: u32,
    target_hz: f64,
) -> f64 {
    let ch = channels.max(1);
    let n = pcm.len() / ch;
    if n == 0 {
        return 0.0;
    }
    let omega = 2.0 * PI * target_hz / f64::from(sample_rate);
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for frame in pcm.chunks_exact(ch) {
        let x = f64::from(frame.first().copied().unwrap_or(0.0));
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    (power.max(0.0).sqrt() * 2.0) / f64::from(u32::try_from(n).unwrap_or(1))
}

fn write_utf8_u32(val: u32, out: &mut Vec<u8>) {
    if val < 0x80 {
        out.push(u8::try_from(val).unwrap_or(0));
    } else if val < 0x800 {
        out.push(u8::try_from(0xC0 | (val >> 6)).unwrap_or(0));
        out.push(u8::try_from(0x80 | (val & 0x3F)).unwrap_or(0));
    } else {
        out.push(u8::try_from(0xE0 | (val >> 12)).unwrap_or(0));
        out.push(u8::try_from(0x80 | ((val >> 6) & 0x3F)).unwrap_or(0));
        out.push(u8::try_from(0x80 | (val & 0x3F)).unwrap_or(0));
    }
}

fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "test PCM helper generates f32"
)]
fn to_f32(v: f64) -> f32 {
    v as f32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "test WAV helper quantizes clamped float to i16"
)]
fn to_i16(v: f64) -> i16 {
    v.clamp(-32768.0, 32767.0) as i16
}
