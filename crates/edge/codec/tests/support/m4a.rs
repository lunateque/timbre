//! Minimal ISO-BMFF M4A (AAC-LC in MP4) builder for codec seek tests.

use rusty_aac::{AacEncoder, AacEncoderConfig, audio_specific_config_bytes};

/// Build a minimal valid ISO-BMFF M4A (AAC-LC in MP4) file with a seekable sample table.
pub(crate) fn make_m4a_aac(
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
    let mut packets: Vec<Vec<u8>> = Vec::new();
    while let Ok(pkt) = enc.next_packet() {
        packets.push(pkt.data);
    }

    let asc = audio_specific_config_bytes(sample_rate, u16::from(channels));
    let total_samples = u32::try_from(packets.len().saturating_mul(1024)).unwrap_or(0);
    let ftyp = mp4_box(*b"ftyp", b"M4A \x00\x00\x00\x00M4A isommp42");

    let mut mdat_payload = Vec::new();
    for p in &packets {
        mdat_payload.extend_from_slice(p);
    }
    let mdat = mp4_box(*b"mdat", &mdat_payload);

    let mdat_data_offset = u32::try_from(ftyp.len() + 8).unwrap_or(0);
    let moov = build_moov(
        sample_rate,
        channels,
        total_samples,
        &asc,
        &packets,
        mdat_data_offset,
    );

    let mut out = Vec::with_capacity(ftyp.len() + mdat.len() + moov.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&mdat);
    out.extend_from_slice(&moov);
    out
}

fn build_moov(
    sample_rate: u32,
    channels: u8,
    total_samples: u32,
    asc: &[u8],
    packets: &[Vec<u8>],
    mdat_data_offset: u32,
) -> Vec<u8> {
    let mut movie_hdr = vec![0u8; 100];
    put_u32(&mut movie_hdr, 12, sample_rate);
    put_u32(&mut movie_hdr, 16, total_samples);
    put_u32(&mut movie_hdr, 20, 0x0001_0000);
    put_u16(&mut movie_hdr, 24, 0x0100);
    put_u32(&mut movie_hdr, 36, 0x0001_0000);
    put_u32(&mut movie_hdr, 52, 0x0001_0000);
    put_u32(&mut movie_hdr, 68, 0x4000_0000);
    put_u32(&mut movie_hdr, 96, 2);
    let movie_hdr_box = mp4_box(*b"mvhd", &movie_hdr);

    let mut track_hdr = vec![0u8; 84];
    put_u32(&mut track_hdr, 0, 0x0000_0003);
    put_u32(&mut track_hdr, 12, 1);
    put_u32(&mut track_hdr, 20, total_samples);
    put_u16(&mut track_hdr, 36, 0x0100);
    put_u32(&mut track_hdr, 40, 0x0001_0000);
    put_u32(&mut track_hdr, 56, 0x0001_0000);
    put_u32(&mut track_hdr, 72, 0x4000_0000);
    let track_hdr_box = mp4_box(*b"tkhd", &track_hdr);

    let mut media_hdr = vec![0u8; 24];
    put_u32(&mut media_hdr, 12, sample_rate);
    put_u32(&mut media_hdr, 16, total_samples);
    let media_hdr_box = mp4_box(*b"mdhd", &media_hdr);

    let mut handler = vec![0u8; 25];
    if let Some(s) = handler.get_mut(8..12) {
        s.copy_from_slice(b"soun");
    }
    let handler_box = mp4_box(*b"hdlr", &handler);

    let smhd_box = mp4_box(*b"smhd", &[0u8; 8]);
    let url_box = mp4_box(*b"url ", &[0, 0, 0, 1]);
    let mut dref = vec![0, 0, 0, 0, 0, 0, 0, 1];
    dref.extend_from_slice(&url_box);
    let dinf_box = mp4_box(*b"dinf", &mp4_box(*b"dref", &dref));

    let stbl_box = build_stbl(sample_rate, channels, asc, packets, mdat_data_offset);

    let mut minf = Vec::new();
    minf.extend_from_slice(&smhd_box);
    minf.extend_from_slice(&dinf_box);
    minf.extend_from_slice(&stbl_box);

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&media_hdr_box);
    mdia.extend_from_slice(&handler_box);
    mdia.extend_from_slice(&mp4_box(*b"minf", &minf));

    let mut trak = Vec::new();
    trak.extend_from_slice(&track_hdr_box);
    trak.extend_from_slice(&mp4_box(*b"mdia", &mdia));

    let mut moov = Vec::new();
    moov.extend_from_slice(&movie_hdr_box);
    moov.extend_from_slice(&mp4_box(*b"trak", &trak));
    mp4_box(*b"moov", &moov)
}

fn build_stbl(
    sample_rate: u32,
    channels: u8,
    asc: &[u8],
    packets: &[Vec<u8>],
    mdat_data_offset: u32,
) -> Vec<u8> {
    let mut esds = vec![0, 0, 0, 0];
    let dec_spec_len = u8::try_from(asc.len()).unwrap_or(2);
    let dec_cfg_len = 13u8.saturating_add(2).saturating_add(dec_spec_len);
    let es_desc_len = 3u8
        .saturating_add(2)
        .saturating_add(dec_cfg_len)
        .saturating_add(3);
    esds.extend_from_slice(&[0x03, es_desc_len, 0x00, 0x01, 0x00]);
    esds.extend_from_slice(&[
        0x04,
        dec_cfg_len,
        0x40,
        0x15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    esds.extend_from_slice(&[0x05, dec_spec_len]);
    esds.extend_from_slice(asc);
    esds.extend_from_slice(&[0x06, 0x01, 0x02]);
    let esds_box = mp4_box(*b"esds", &esds);

    let mut mp4a = vec![0u8; 28];
    put_u16(&mut mp4a, 6, 1);
    put_u16(&mut mp4a, 16, u16::from(channels));
    put_u16(&mut mp4a, 18, 16);
    put_u16(&mut mp4a, 24, u16::try_from(sample_rate).unwrap_or(44_100));
    mp4a.extend_from_slice(&esds_box);
    let mut sample_desc = vec![0, 0, 0, 0, 0, 0, 0, 1];
    sample_desc.extend_from_slice(&mp4_box(*b"mp4a", &mp4a));
    let sample_desc_box = mp4_box(*b"stsd", &sample_desc);

    let pkt_count = u32::try_from(packets.len()).unwrap_or(0);
    let mut time_to_sample = vec![0u8; 16];
    put_u32(&mut time_to_sample, 4, 1);
    put_u32(&mut time_to_sample, 8, pkt_count);
    put_u32(&mut time_to_sample, 12, 1024);
    let time_to_sample_box = mp4_box(*b"stts", &time_to_sample);

    let mut sample_to_chunk = vec![0u8; 20];
    put_u32(&mut sample_to_chunk, 4, 1);
    put_u32(&mut sample_to_chunk, 8, 1);
    put_u32(&mut sample_to_chunk, 12, pkt_count.max(1));
    put_u32(&mut sample_to_chunk, 16, 1);
    let sample_to_chunk_box = mp4_box(*b"stsc", &sample_to_chunk);

    let mut sample_sizes = vec![0u8; 12 + packets.len() * 4];
    put_u32(&mut sample_sizes, 8, pkt_count);
    for (i, p) in packets.iter().enumerate() {
        put_u32(
            &mut sample_sizes,
            12 + i * 4,
            u32::try_from(p.len()).unwrap_or(0),
        );
    }
    let sample_sizes_box = mp4_box(*b"stsz", &sample_sizes);

    let mut chunk_offsets = vec![0u8; 12];
    put_u32(&mut chunk_offsets, 4, 1);
    put_u32(&mut chunk_offsets, 8, mdat_data_offset);
    let chunk_offsets_box = mp4_box(*b"stco", &chunk_offsets);

    let mut stbl = Vec::new();
    for b in [
        &sample_desc_box,
        &time_to_sample_box,
        &sample_to_chunk_box,
        &sample_sizes_box,
        &chunk_offsets_box,
    ] {
        stbl.extend_from_slice(b);
    }
    mp4_box(*b"stbl", &stbl)
}

fn mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(8 + payload.len()).unwrap_or(8);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(payload);
    out
}

fn put_u32(buf: &mut [u8], off: usize, val: u32) {
    if let Some(s) = buf.get_mut(off..off + 4) {
        s.copy_from_slice(&val.to_be_bytes());
    }
}

fn put_u16(buf: &mut [u8], off: usize, val: u16) {
    if let Some(s) = buf.get_mut(off..off + 2) {
        s.copy_from_slice(&val.to_be_bytes());
    }
}
