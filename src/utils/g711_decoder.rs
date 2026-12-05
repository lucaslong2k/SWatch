const fn compute_alaw_sample(mut alaw: u8) -> i16 {
    alaw ^= 0x55;
    let sign = alaw & 0x80;
    let exponent = (alaw & 0x70) >> 4;
    let data = (alaw & 0x0F) as i32;
    let mut t = (data << 4) + 8;
    if exponent != 0 {
        t += 0x100;
    }
    if exponent > 1 {
        t <<= exponent - 1;
    }
    if sign != 0 {
        t as i16
    } else {
        -(t as i16)
    }
}

const fn compute_ulaw_sample(mut ulaw: u8) -> i16 {
    ulaw = !ulaw;
    let sign = ulaw & 0x80;
    let exponent = (ulaw & 0x70) >> 4;
    let mantissa = (ulaw & 0x0F) as i32;
    let mut t = ((mantissa << 3) + 0x84) << exponent;
    t -= 0x84;
    if sign != 0 {
        -(t as i16)
    } else {
        t as i16
    }
}

const fn build_alaw_table() -> [i16; 256] {
    let mut table = [0i16; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = compute_alaw_sample(i as u8);
        i += 1;
    }
    table
}

const fn build_ulaw_table() -> [i16; 256] {
    let mut table = [0i16; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = compute_ulaw_sample(i as u8);
        i += 1;
    }
    table
}

/// Compile-time ITU-T G.711 A-law (`PCMA`) -> 16-bit signed PCM lookup table (~0% CPU).
pub static ALAW_TO_I16: [i16; 256] = build_alaw_table();

/// Compile-time ITU-T G.711 mu-law (`PCMU`) -> 16-bit signed PCM lookup table (~0% CPU).
pub static ULAW_TO_I16: [i16; 256] = build_ulaw_table();

#[inline]
pub fn decode_alaw_sample(byte: u8) -> i16 {
    ALAW_TO_I16[usize::from(byte)]
}

#[inline]
pub fn decode_ulaw_sample(byte: u8) -> i16 {
    ULAW_TO_I16[usize::from(byte)]
}

/// Decodes a G.711 A-law (`PCMA`) byte slice into 16-bit signed little-endian PCM bytes (`8000 Hz`).
pub fn decode_alaw_to_pcm16_le(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.extend_from_slice(&ALAW_TO_I16[usize::from(b)].to_le_bytes());
    }
    out
}

/// Decodes a G.711 mu-law (`PCMU`) byte slice into 16-bit signed little-endian PCM bytes (`8000 Hz`).
pub fn decode_ulaw_to_pcm16_le(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.extend_from_slice(&ULAW_TO_I16[usize::from(b)].to_le_bytes());
    }
    out
}

/// Encodes one 16-bit linear PCM sample into ITU-T G.711 mu-law (`PCMU`, ~0% CPU).
#[inline]
pub fn encode_pcm16_sample_to_ulaw(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;
    let mut pcm = i32::from(sample);
    let sign = if pcm < 0 {
        pcm = pcm.saturating_neg();
        0x80u8
    } else {
        0u8
    };
    if pcm > CLIP {
        pcm = CLIP;
    }
    pcm += BIAS;
    let mut exp = 7u8;
    let mut exp_mask = 0x4000i32;
    while exp > 0 && (pcm & exp_mask) == 0 {
        exp -= 1;
        exp_mask >>= 1;
    }
    let mantissa = ((pcm >> (exp + 3)) & 0x0F) as u8;
    !(sign | (exp << 4) | mantissa)
}

/// Encodes one 16-bit linear PCM sample into ITU-T G.711 A-law (`PCMA`, ~0% CPU).
#[inline]
pub fn encode_pcm16_sample_to_alaw(sample: i16) -> u8 {
    let mut pcm = i32::from(sample);
    let sign = if pcm >= 0 {
        0xD5u8
    } else {
        pcm = (-pcm - 1).min(32767);
        0x55u8
    };
    let mut mask = 0x4000i32;
    let mut exp = 7u8;
    while exp > 1 && (pcm & mask) == 0 {
        exp -= 1;
        mask >>= 1;
    }
    if exp == 1 && pcm < 0x100 {
        let mantissa = ((pcm >> 4) & 0x0F) as u8;
        mantissa ^ sign
    } else {
        let mantissa = ((pcm >> (exp + 3)) & 0x0F) as u8;
        ((exp << 4) | mantissa) ^ sign
    }
}

/// Encodes a little-endian 16-bit mono PCM byte slice into G.711 mu-law (`PCMU`).
pub fn encode_pcm16_le_to_ulaw(pcm_le: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pcm_le.len() / 2);
    for &chunk in pcm_le.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes(chunk);
        out.push(encode_pcm16_sample_to_ulaw(sample));
    }
    out
}

/// Encodes a little-endian 16-bit mono PCM byte slice into G.711 A-law (`PCMA`).
pub fn encode_pcm16_le_to_alaw(pcm_le: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pcm_le.len() / 2);
    for &chunk in pcm_le.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes(chunk);
        out.push(encode_pcm16_sample_to_alaw(sample));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_roundtrip_preserves_polarity_and_magnitude() {
        let samples = [-24000i16, -4096, -320, 0, 320, 4096, 24000];
        let mut pcm_bytes = Vec::new();
        for s in samples {
            pcm_bytes.extend_from_slice(&s.to_le_bytes());
        }

        let ulaw = encode_pcm16_le_to_ulaw(&pcm_bytes);
        let decoded_u = decode_ulaw_to_pcm16_le(&ulaw);
        assert_eq!(ulaw.len(), samples.len());
        assert_eq!(decoded_u.len(), pcm_bytes.len());

        let alaw = encode_pcm16_le_to_alaw(&pcm_bytes);
        let decoded_a = decode_alaw_to_pcm16_le(&alaw);
        assert_eq!(alaw.len(), samples.len());
        assert_eq!(decoded_a.len(), pcm_bytes.len());

        for (idx, orig) in samples.iter().enumerate() {
            let u_val = i16::from_le_bytes([decoded_u[idx * 2], decoded_u[idx * 2 + 1]]);
            let a_val = i16::from_le_bytes([decoded_a[idx * 2], decoded_a[idx * 2 + 1]]);
            assert!((i32::from(*orig) - i32::from(u_val)).abs() <= 1024);
            assert!((i32::from(*orig) - i32::from(a_val)).abs() <= 1024);
        }
    }
}
