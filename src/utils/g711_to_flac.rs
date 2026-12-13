use bytes::{BufMut, Bytes};

pub use crate::utils::flac_frame_crc::GopFlacRemuxSpec;
use crate::utils::flac_frame_crc::{
    crc8_flac, crc16_flac, sample_rate_code, utf8_u64_len, write_utf8_u64,
};
use crate::utils::g711_decoder::{ALAW_TO_I16, ULAW_TO_I16};
pub use crate::utils::g711_kind::G711Kind;

pub const FLAC_MAX_BLOCK_SAMPLES: u32 = 1024;
pub const FLAC_MIN_BLOCK_SAMPLES: u32 = 16;

/// Pure-Rust zero-transcode-overhead G.711 (`PCMA`/`PCMU`) to Verbatim `fLaC` (`dfLa`) remuxer.
/// Produces RFC 9639 compliant FLAC frames natively playable in Chromium/Firefox/Safari `<video>`.
pub struct G711ToFlacRemuxer;

impl G711ToFlacRemuxer {
    /// Builds an 86-byte ISO BMFF `fLaC` `AudioSampleEntry` box containing a 50-byte `dfLa` box.
    pub fn build_flac_sample_entry(
        sample_rate: u32,
        channels: u16,
        max_block_samples: u16,
    ) -> Vec<u8> {
        let rate = sample_rate.clamp(8_000, 655_350);
        let ch = channels.clamp(1, 8);
        let max_bs = max_block_samples.max(FLAC_MIN_BLOCK_SAMPLES as u16);

        let mut dfla = Vec::with_capacity(50);
        dfla.put_u32(50);
        dfla.extend_from_slice(b"dfLa");
        dfla.put_u32(0); // FullBox version 0, flags 0
        // Last metadata block (0x80) | STREAMINFO type (0x00), length = 34 (0x000022)
        dfla.put_u32(0x8000_0022);
        // STREAMINFO (34 bytes)
        dfla.put_u16(FLAC_MIN_BLOCK_SAMPLES as u16);
        dfla.put_u16(max_bs);
        dfla.extend_from_slice(&[0u8; 6]); // min/max frame size unknown (0)
        let packed_meta = ((u64::from(rate) & 0xF_FFFF) << 44)
            | ((u64::from(ch - 1) & 0x7) << 41)
            | (15u64 << 36); // 16 bits per sample -> stored as (16 - 1) = 15, total_samples = 0
        dfla.put_u64(packed_meta);
        dfla.extend_from_slice(&[0u8; 16]); // MD5 signature unset (0)

        let total_len = (8 + 28 + dfla.len()) as u32;
        let mut entry = Vec::with_capacity(total_len as usize);
        entry.put_u32(total_len);
        entry.extend_from_slice(b"fLaC");
        entry.extend_from_slice(&[0u8; 6]); // reserved
        entry.put_u16(1); // data_reference_index
        entry.extend_from_slice(&[0u8; 8]); // reserved
        entry.put_u16(ch);
        entry.put_u16(16); // samplesize = 16-bit
        entry.put_u32(0); // pre_defined + reserved
        entry.put_u32(rate.min(65_535) << 16); // 16.16 fixed-point sample rate
        entry.extend_from_slice(&dfla);
        entry
    }

    /// Splits a GOP's total sample count per channel into valid RFC 9639 block sizes
    /// (`16..=1024`), rebalancing the final two blocks when the tail would be `< 16`
    /// so the sum matches `total_samples_per_ch` exactly for any input `>= 16`.
    pub fn split_block_samples(total_samples_per_ch: u64) -> Vec<u32> {
        if total_samples_per_ch == 0 {
            return Vec::new();
        }
        if total_samples_per_ch < u64::from(FLAC_MIN_BLOCK_SAMPLES) {
            return vec![FLAC_MIN_BLOCK_SAMPLES];
        }
        let max_bs = u64::from(FLAC_MAX_BLOCK_SAMPLES);
        let min_bs = u64::from(FLAC_MIN_BLOCK_SAMPLES);
        let full_blocks = (total_samples_per_ch / max_bs) as usize;
        let rem = total_samples_per_ch % max_bs;

        let mut blocks = Vec::with_capacity(full_blocks + 1);
        if rem > 0 && rem < min_bs && full_blocks > 0 {
            blocks.resize(full_blocks - 1, FLAC_MAX_BLOCK_SAMPLES);
            let combined = max_bs + rem;
            let first = (combined / 2) as u32;
            let second = (combined - u64::from(first)) as u32;
            blocks.push(first);
            blocks.push(second);
        } else {
            blocks.resize(full_blocks, FLAC_MAX_BLOCK_SAMPLES);
            if rem > 0 {
                blocks.push(rem as u32);
            }
        }
        blocks
    }

    /// Computes the exact byte length of one Verbatim FLAC frame deterministically
    /// from header parameters alone (zero dependency on audio sample values).
    pub fn verbatim_frame_byte_len(
        block_samples: u32,
        sample_rate: u32,
        channels: u16,
        start_sample: u64,
    ) -> usize {
        let n = block_samples.clamp(FLAC_MIN_BLOCK_SAMPLES, 65_536) as usize;
        let ch = usize::from(channels.clamp(1, 8));
        let utf8_len = utf8_u64_len(start_sample);
        let bs_trailer_len = if n <= 256 { 1 } else { 2 };
        let (_, sr_trailer_len) = sample_rate_code(sample_rate);
        // 4-byte sync/header + utf8(start_sample) + bs_trailer + sr_trailer + 1-byte CRC8
        // + ch * (1-byte subframe header + 2 * n bytes PCM16BE) + 2-byte CRC16
        4 + utf8_len + bs_trailer_len + sr_trailer_len + 1 + ch * (1 + 2 * n) + 2
    }

    /// Plans a `GopFlacRemuxSpec` and returns `(spec, frame_sizes)` where `frame_sizes[i]`
    /// matches the exact byte size of `block_samples[i]`.
    pub fn plan_gop_spec(
        kind: G711Kind,
        sample_rate: u32,
        channels: u16,
        start_sample: u64,
        raw_audio_offset: u64,
        raw_audio_bytes: usize,
        total_samples_per_ch: u64,
    ) -> (GopFlacRemuxSpec, Vec<u32>) {
        let rate = sample_rate.max(8_000);
        let ch = channels.clamp(1, 8);
        let block_samples = Self::split_block_samples(total_samples_per_ch);
        let mut frame_sizes = Vec::with_capacity(block_samples.len());
        let mut cur_sample = start_sample;
        let mut out_audio_bytes = 0usize;
        for &bs in &block_samples {
            let sz = Self::verbatim_frame_byte_len(bs, rate, ch, cur_sample);
            frame_sizes.push(sz as u32);
            out_audio_bytes += sz;
            cur_sample = cur_sample.saturating_add(u64::from(bs));
        }
        let spec = GopFlacRemuxSpec {
            kind,
            sample_rate: rate,
            channels: ch,
            start_sample,
            raw_audio_offset,
            raw_audio_bytes,
            block_samples,
            out_audio_bytes,
        };
        (spec, frame_sizes)
    }

    /// Encodes one RFC 9639 Verbatim FLAC frame (`0xFF 0xF9` variable blocksize) from interleaved 16-bit PCM.
    pub fn encode_verbatim_frame(
        interleaved_pcm: &[i16],
        sample_rate: u32,
        channels: u16,
        start_sample: u64,
    ) -> Vec<u8> {
        let ch = usize::from(channels.clamp(1, 8));
        let raw_samples_per_ch = interleaved_pcm.len() / ch;
        let n = raw_samples_per_ch.clamp(FLAC_MIN_BLOCK_SAMPLES as usize, 65_536);
        let expected_len =
            Self::verbatim_frame_byte_len(n as u32, sample_rate, ch as u16, start_sample);
        let mut out = Vec::with_capacity(expected_len);

        let bs_code: u8 = if n <= 256 { 0x06 } else { 0x07 };
        let (sr_code, sr_trailer_len) = sample_rate_code(sample_rate);
        let ch_code = ((ch - 1) & 0x07) as u8;
        let ss_code: u8 = 0x04; // 16-bit

        out.push(0xFF);
        out.push(0xF9); // variable blocksize -> UTF-8 field carries sample number
        out.push((bs_code << 4) | sr_code);
        out.push((ch_code << 4) | (ss_code << 1));
        write_utf8_u64(&mut out, start_sample);

        if bs_code == 0x06 {
            out.push((n - 1) as u8);
        } else {
            out.put_u16((n - 1) as u16);
        }
        if sr_trailer_len == 2 {
            if sr_code == 0x0D {
                out.put_u16(sample_rate.min(65_535) as u16);
            } else {
                out.put_u16((sample_rate / 10).min(65_535) as u16);
            }
        }
        let crc8 = crc8_flac(&out);
        out.push(crc8);

        for c in 0..ch {
            out.push(0x02); // VERBATIM subframe, 0 wasted bits
            for s in 0..n {
                let sample = interleaved_pcm.get(s * ch + c).copied().unwrap_or(0);
                out.put_i16(sample);
            }
        }

        let crc16 = crc16_flac(&out);
        out.put_u16(crc16);
        debug_assert_eq!(out.len(), expected_len);
        out
    }

    /// Decodes a GOP's raw G.711 bytes (`PCMA`/`PCMU`) via LUT and packs them into the exact
    /// Verbatim FLAC frames described by `spec`, padding silence zeros if `raw_g711` is shorter.
    pub fn encode_gop_frames(spec: &GopFlacRemuxSpec, raw_g711: &[u8]) -> Bytes {
        let ch = usize::from(spec.channels.clamp(1, 8));
        let total_samples_per_ch: usize = spec.block_samples.iter().map(|&b| b as usize).sum();
        let total_i16 = total_samples_per_ch * ch;
        let mut pcm = Vec::with_capacity(total_i16);
        let lut = match spec.kind {
            G711Kind::Alaw => &ALAW_TO_I16,
            G711Kind::Ulaw => &ULAW_TO_I16,
        };
        for &b in raw_g711.iter().take(total_i16) {
            pcm.push(lut[usize::from(b)]);
        }
        if pcm.len() < total_i16 {
            pcm.resize(total_i16, 0i16);
        }

        let mut out = Vec::with_capacity(spec.out_audio_bytes);
        let mut cur_sample = spec.start_sample;
        let mut sample_cursor = 0usize;
        for &bs in &spec.block_samples {
            let count = (bs as usize) * ch;
            let frame = Self::encode_verbatim_frame(
                &pcm[sample_cursor..sample_cursor + count],
                spec.sample_rate,
                spec.channels,
                cur_sample,
            );
            out.extend_from_slice(&frame);
            sample_cursor += count;
            cur_sample = cur_sample.saturating_add(u64::from(bs));
        }
        debug_assert_eq!(out.len(), spec.out_audio_bytes);
        Bytes::from(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_sample_entry_has_valid_iso_bmff_dfla_layout() {
        for &(rate, ch) in &[(8_000u32, 1u16), (16_000, 1), (16_000, 2), (48_000, 2)] {
            let entry = G711ToFlacRemuxer::build_flac_sample_entry(rate, ch, 1024);
            assert_eq!(entry.len(), 86);
            assert_eq!(u32::from_be_bytes(entry[0..4].try_into().unwrap()), 86);
            assert_eq!(&entry[4..8], b"fLaC");
            assert_eq!(u16::from_be_bytes(entry[24..26].try_into().unwrap()), ch);
            assert_eq!(u16::from_be_bytes(entry[26..28].try_into().unwrap()), 16);
            assert_eq!(u32::from_be_bytes(entry[36..40].try_into().unwrap()), 50);
            assert_eq!(&entry[40..44], b"dfLa");
            assert_eq!(&entry[48..52], &[0x80, 0x00, 0x00, 34]);
        }
    }

    #[test]
    fn split_block_samples_preserves_exact_total_and_min_block_size() {
        for total in [
            16u64, 160, 512, 560, 1024, 1025, 1030, 1039, 1040, 2048, 2055, 32_000,
        ] {
            let blocks = G711ToFlacRemuxer::split_block_samples(total);
            assert!(blocks.iter().all(|&b| (16..=1024).contains(&b)));
            let sum: u64 = blocks.iter().map(|&b| u64::from(b)).sum();
            assert_eq!(sum, total, "total={total}, blocks={blocks:?}");
        }
    }

    #[test]
    fn verbatim_frame_byte_len_matches_encoded_output_across_edge_cases() {
        let rates = [8_000u32, 16_000, 11_025, 44_100, 48_000];
        let sizes = [16u32, 160, 255, 256, 257, 512, 560, 1024];
        let starts = [
            0u64,
            127,
            128,
            2048,
            65_536,
            2_097_152,
            u64::from(u32::MAX) + 77,
        ];

        for &rate in &rates {
            for &ch in &[1u16, 2u16] {
                for &sz in &sizes {
                    for &start in &starts {
                        let pcm = vec![1234i16; (sz as usize) * usize::from(ch)];
                        let predicted =
                            G711ToFlacRemuxer::verbatim_frame_byte_len(sz, rate, ch, start);
                        let encoded =
                            G711ToFlacRemuxer::encode_verbatim_frame(&pcm, rate, ch, start);
                        assert_eq!(
                            encoded.len(),
                            predicted,
                            "rate={rate} ch={ch} sz={sz} start={start}"
                        );
                        assert_eq!(&encoded[0..2], &[0xFF, 0xF9]);
                    }
                }
            }
        }
    }

    #[test]
    fn gop_plan_and_encode_exact_bytes_with_silence_padding() {
        let (spec, frame_sizes) =
            G711ToFlacRemuxer::plan_gop_spec(G711Kind::Alaw, 16_000, 1, 32_000, 4096, 512, 2_055);
        let raw_g711 = vec![0x55u8; 512];
        let flac = G711ToFlacRemuxer::encode_gop_frames(&spec, &raw_g711);
        assert_eq!(flac.len(), spec.out_audio_bytes);
        let sum_sizes: usize = frame_sizes.iter().map(|&s| s as usize).sum();
        assert_eq!(sum_sizes, flac.len());
    }
}
