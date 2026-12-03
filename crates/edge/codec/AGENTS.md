# timbre-edge-codec

## Purpose

Pure-Rust streaming audio decoding, seeking, channel downmixing, rational
polyphase Kaiser-windowed sinc resampling, and streaming encoding to Ogg Opus,
MP3, and ADTS AAC-LC. External codec crates (`symphonia`, `opus-pure`,
`rusty_mp3`, `rusty_aac`) are isolated behind this edge crate.

Decoding validates channel count (`1..=8`) and sample rate (`8_000..=384_000` Hz)
before allocating PCM buffers, caps consecutive recoverable decode errors at 64,
and bounds seek discard (10 s) and unseekable decode-skip (30 s). Exact length
estimation is supported for Ogg Opus (CBR with fixed packets per page) and CBR
MP3, with a backstop that preserves stream framing if a container header lies.

## Ports

None. Exposes `TranscodePipeline`, `probe_head_only`, output parameter helpers,
DSP/resampler primitives, and the Ogg Opus muxer. The `fuzzing` feature exposes
in-memory entry points for the Ogg muxer and resampler.

## Signals

None.

## Failures

See `src/failures.rs`. Returns typed failures for I/O (`codec.io`), unsupported
formats (`codec.unsupported`), invalid or corrupt media (`codec.invalid`),
unseekable offsets past the skip cap (`codec.unseekable`), and encoder errors
(`codec.encode`).
