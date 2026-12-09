# timbre-edge-codec

## Purpose

Pure-Rust streaming audio decoding, seeking, channel downmixing, rational
polyphase Kaiser-windowed sinc resampling, and streaming encoding to Ogg Opus,
MP3, and ADTS AAC-LC. External codec crates (`symphonia`, `opus-pure`,
`rusty_mp3`, `rusty_aac`) are isolated behind this edge crate.

Decoding validates channel count (`1..=8`) and sample rate (`8_000..=384_000` Hz)
before allocating PCM buffers, caps consecutive recoverable decode errors at 64,
caps Symphonia probe/seek reads at 16 MiB so unindexed containers fail cleanly,
and bounds seek discard (10 s, reflected in clamped `actual_start`) and
unseekable decode-skip (30 s, clamping exact-length raw ADTS seeks past EOF
within 30 s). Exact length estimation is supported for Ogg Opus (CBR with fixed
packets per page) and CBR MP3: before committing a fixed `Content-Length`,
containers whose declared duration exceeds the 5 s tail-verification margin are
probed near their tail and fall back to chunked framing (`content_length: None`)
if decodable audio does not reach within that margin, while the encoder backstop
preserves stream framing for smaller header discrepancies. Both
`TranscodePipeline::open_and_prime` and
`probe_head_only` (which seeks without allocating a PCM decoder) report the
exact post-seek `actual_start` offset in `ProbeInfo`.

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
