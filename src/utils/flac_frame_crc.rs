use super::g711_kind::G711Kind;

const fn build_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn build_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC8_TABLE: [u8; 256] = build_crc8_table();
static CRC16_TABLE: [u16; 256] = build_crc16_table();

/// Deterministic specification describing how one GOP's G.711 payload maps to RFC 9639
/// Verbatim FLAC frames inside `mdat` without reading audio payload bytes during Pass 1.
#[derive(Debug, Clone)]
pub struct GopFlacRemuxSpec {
    pub kind: G711Kind,
    pub sample_rate: u32,
    pub channels: u16,
    pub start_sample: u64,
    pub raw_audio_offset: u64,
    pub raw_audio_bytes: usize,
    pub block_samples: Vec<u32>,
    pub out_audio_bytes: usize,
}

pub fn sample_rate_code(sample_rate: u32) -> (u8, usize) {
    match sample_rate {
        8_000 => (0x04, 0),
        16_000 => (0x05, 0),
        22_050 => (0x06, 0),
        24_000 => (0x07, 0),
        32_000 => (0x08, 0),
        44_100 => (0x09, 0),
        48_000 => (0x0A, 0),
        r if r <= 65_535 => (0x0D, 2),
        _ => (0x0E, 2),
    }
}

pub fn utf8_u64_len(val: u64) -> usize {
    if val < 0x80 {
        1
    } else if val < 0x800 {
        2
    } else if val < 0x1_0000 {
        3
    } else if val < 0x20_0000 {
        4
    } else if val < 0x400_0000 {
        5
    } else if val < 0x8000_0000 {
        6
    } else {
        7
    }
}

pub fn write_utf8_u64(out: &mut Vec<u8>, val: u64) {
    let v = val & 0x000F_FFFF_FFFF; // RFC 9639 36-bit max sample number
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x800 {
        out.push(0xC0 | ((v >> 6) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x1_0000 {
        out.push(0xE0 | ((v >> 12) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x20_0000 {
        out.push(0xF0 | ((v >> 18) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x400_0000 {
        out.push(0xF8 | ((v >> 24) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x8000_0000 {
        out.push(0xFC | ((v >> 30) as u8));
        out.push(0x80 | (((v >> 24) & 0x3F) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else {
        out.push(0xFE);
        out.push(0x80 | (((v >> 30) & 0x3F) as u8));
        out.push(0x80 | (((v >> 24) & 0x3F) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    }
}

pub fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc = CRC8_TABLE[usize::from(crc ^ b)];
    }
    crc
}

pub fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        let idx = ((crc >> 8) as u8) ^ b;
        crc = (crc << 8) ^ CRC16_TABLE[usize::from(idx)];
    }
    crc
}
