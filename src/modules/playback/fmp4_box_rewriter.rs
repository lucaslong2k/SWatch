use bytes::BufMut;

use crate::utils::g711_to_flac::{FLAC_MAX_BLOCK_SAMPLES, G711ToFlacRemuxer};

use super::fragment_stream_splicer::{
    FALLBACK_AUDIO_SAMPLE_TICKS, FALLBACK_VIDEO_SAMPLE_TICKS, InitAudioMeta, QueuedGopSlice,
    VIDEO_TIMESCALE,
};

pub fn build_sidx_box(slices: &[QueuedGopSlice]) -> Vec<u8> {
    let ref_count = slices.len().min(u16::MAX as usize);
    let total_size = 32 + ref_count * 12;
    let mut out = Vec::with_capacity(total_size);
    out.put_u32(total_size as u32);
    out.extend_from_slice(b"sidx");
    out.put_u32(0);
    out.put_u32(1);
    out.put_u32(VIDEO_TIMESCALE as u32);
    out.put_u32(0);
    out.put_u32(0);
    out.put_u16(0);
    out.put_u16(ref_count as u16);
    for slice in slices.iter().take(ref_count) {
        let ref_sz = (slice.out_frag_size as u32) & 0x7FFF_FFFF;
        let sub_dur = slice.video_ticks.min(u64::from(u32::MAX)).max(1) as u32;
        let sap = (1u32 << 31) | (1u32 << 28);
        out.put_u32(ref_sz);
        out.put_u32(sub_dur);
        out.put_u32(sap);
    }
    out
}

pub fn rewrite_init_segment(
    raw: &[u8],
    strip_audio: bool,
    total_duration_90k: Option<u64>,
) -> Vec<u8> {
    rewrite_init_segment_inner(raw, strip_audio, None, total_duration_90k)
}

pub(super) fn rewrite_init_segment_inner(
    raw: &[u8],
    strip_audio: bool,
    remux_audio_flac: Option<(u32, u16)>,
    total_duration_90k: Option<u64>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 128);
    let mut pos = 0usize;
    while pos + 8 <= raw.len() {
        let len = u32::from_be_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        if len < 8 || pos + len > raw.len() {
            break;
        }
        let tag = &raw[pos + 4..pos + 8];
        let body = &raw[pos + 8..pos + len];
        if tag == b"moov" {
            let mvhd_timescale = extract_mvhd_timescale(body).unwrap_or(VIDEO_TIMESCALE);
            let mut moov_body = Vec::with_capacity(body.len() + 128);
            let mut cpos = 0usize;
            while cpos + 8 <= body.len() {
                let clen = u32::from_be_bytes([
                    body[cpos],
                    body[cpos + 1],
                    body[cpos + 2],
                    body[cpos + 3],
                ]) as usize;
                if clen < 8 || cpos + clen > body.len() {
                    break;
                }
                let ctag = &body[cpos + 4..cpos + 8];
                let cbody = &body[cpos + 8..cpos + clen];
                if ctag == b"mvhd" {
                    let mut mvhd_buf = body[cpos..cpos + clen].to_vec();
                    if let Some(dur90k) = total_duration_90k {
                        let scaled = scale_ticks(dur90k, mvhd_timescale);
                        patch_mvhd_duration(&mut mvhd_buf, scaled);
                    }
                    if strip_audio && mvhd_buf.len() >= 108 {
                        let tail = mvhd_buf.len() - 4;
                        mvhd_buf[tail..tail + 4].copy_from_slice(&2u32.to_be_bytes());
                    }
                    moov_body.extend_from_slice(&mvhd_buf);
                } else if ctag == b"trak" {
                    let is_audio = trak_is_audio(cbody);
                    if !(strip_audio && is_audio) {
                        let flac_opt = if is_audio { remux_audio_flac } else { None };
                        let trak = rewrite_trak_box(
                            cbody,
                            total_duration_90k,
                            mvhd_timescale,
                            flac_opt,
                        );
                        moov_body.extend_from_slice(&trak);
                    }
                } else if ctag == b"mvex" {
                    let mvex = rewrite_mvex_box(cbody, strip_audio, total_duration_90k);
                    moov_body.extend_from_slice(&mvex);
                } else {
                    moov_body.extend_from_slice(&body[cpos..cpos + clen]);
                }
                cpos += clen;
            }
            out.put_u32((8 + moov_body.len()) as u32);
            out.extend_from_slice(b"moov");
            out.extend_from_slice(&moov_body);
        } else {
            out.extend_from_slice(&raw[pos..pos + len]);
        }
        pos += len;
    }
    out
}

pub(super) fn scale_ticks(ticks_90k: u64, target_timescale: u64) -> u64 {
    if target_timescale == VIDEO_TIMESCALE {
        return ticks_90k;
    }
    if ticks_90k == 0 {
        return 0;
    }
    ((u128::from(ticks_90k) * u128::from(target_timescale)) / u128::from(VIDEO_TIMESCALE))
        .max(1) as u64
}

fn extract_mvhd_timescale(moov_body: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos + 8 <= moov_body.len() {
        let len = u32::from_be_bytes(moov_body[pos..pos + 4].try_into().ok()?) as usize;
        if len < 8 || pos + len > moov_body.len() {
            break;
        }
        if &moov_body[pos + 4..pos + 8] == b"mvhd" && len >= 24 {
            let ver = moov_body[pos + 8];
            let ts = if ver == 1 && len >= 32 {
                u32::from_be_bytes(moov_body[pos + 28..pos + 32].try_into().ok()?)
            } else {
                u32::from_be_bytes(moov_body[pos + 20..pos + 24].try_into().ok()?)
            };
            if ts > 0 {
                return Some(u64::from(ts));
            }
        }
        pos += len;
    }
    None
}

pub(super) fn extract_init_video_stsd(raw_init: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    while pos + 8 <= raw_init.len() {
        let len = u32::from_be_bytes(raw_init[pos..pos + 4].try_into().ok()?) as usize;
        if len < 8 || pos + len > raw_init.len() {
            break;
        }
        if &raw_init[pos + 4..pos + 8] == b"moov" {
            let moov = &raw_init[pos + 8..pos + len];
            let mut cpos = 0usize;
            while cpos + 8 <= moov.len() {
                let clen = u32::from_be_bytes(moov[cpos..cpos + 4].try_into().ok()?) as usize;
                if clen < 8 || cpos + clen > moov.len() {
                    break;
                }
                if &moov[cpos + 4..cpos + 8] == b"trak" {
                    let trak = &moov[cpos + 8..cpos + clen];
                    if !trak_is_audio(trak)
                        && let Some(stsd) = extract_trak_stsd_box(trak)
                    {
                        return Some(stsd);
                    }
                }
                cpos += clen;
            }
        }
        pos += len;
    }
    None
}

fn extract_trak_stsd_box(trak_body: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    while pos + 8 <= trak_body.len() {
        let len = u32::from_be_bytes(trak_body[pos..pos + 4].try_into().ok()?) as usize;
        if len < 8 || pos + len > trak_body.len() {
            break;
        }
        if &trak_body[pos + 4..pos + 8] == b"mdia" {
            let mdia = &trak_body[pos + 8..pos + len];
            let mut mpos = 0usize;
            while mpos + 8 <= mdia.len() {
                let mlen = u32::from_be_bytes(mdia[mpos..mpos + 4].try_into().ok()?) as usize;
                if mlen < 8 || mpos + mlen > mdia.len() {
                    break;
                }
                if &mdia[mpos + 4..mpos + 8] == b"minf" {
                    let minf = &mdia[mpos + 8..mpos + mlen];
                    let mut ipos = 0usize;
                    while ipos + 8 <= minf.len() {
                        let ilen =
                            u32::from_be_bytes(minf[ipos..ipos + 4].try_into().ok()?) as usize;
                        if ilen < 8 || ipos + ilen > minf.len() {
                            break;
                        }
                        if &minf[ipos + 4..ipos + 8] == b"stbl" {
                            let stbl = &minf[ipos + 8..ipos + ilen];
                            let mut spos = 0usize;
                            while spos + 8 <= stbl.len() {
                                let slen = u32::from_be_bytes(
                                    stbl[spos..spos + 4].try_into().ok()?,
                                ) as usize;
                                if slen < 8 || spos + slen > stbl.len() {
                                    break;
                                }
                                if &stbl[spos + 4..spos + 8] == b"stsd" {
                                    return Some(stbl[spos..spos + slen].to_vec());
                                }
                                spos += slen;
                            }
                        }
                        ipos += ilen;
                    }
                }
                mpos += mlen;
            }
        }
        pos += len;
    }
    None
}

pub(super) fn extract_init_audio_meta(raw_init: &[u8]) -> Option<InitAudioMeta> {
    let mut pos = 0usize;
    while pos + 8 <= raw_init.len() {
        let len = u32::from_be_bytes(raw_init[pos..pos + 4].try_into().ok()?) as usize;
        if len < 8 || pos + len > raw_init.len() {
            break;
        }
        if &raw_init[pos + 4..pos + 8] == b"moov" {
            let moov = &raw_init[pos + 8..pos + len];
            let mut cpos = 0usize;
            while cpos + 8 <= moov.len() {
                let clen = u32::from_be_bytes(moov[cpos..cpos + 4].try_into().ok()?) as usize;
                if clen < 8 || cpos + clen > moov.len() {
                    break;
                }
                if &moov[cpos + 4..cpos + 8] == b"trak" {
                    let trak = &moov[cpos + 8..cpos + clen];
                    if trak_is_audio(trak) {
                        return parse_audio_trak_meta(trak);
                    }
                }
                cpos += clen;
            }
        }
        pos += len;
    }
    None
}

fn parse_audio_trak_meta(trak_body: &[u8]) -> Option<InitAudioMeta> {
    let mut timescale = 8_000u32;
    let mut channels = 1u16;
    let mut fourcc = *b"none";
    let mut pos = 0usize;
    while pos + 8 <= trak_body.len() {
        let len = u32::from_be_bytes(trak_body[pos..pos + 4].try_into().ok()?) as usize;
        if len < 8 || pos + len > trak_body.len() {
            break;
        }
        if &trak_body[pos + 4..pos + 8] == b"mdia" {
            let mdia = &trak_body[pos + 8..pos + len];
            let mut mpos = 0usize;
            while mpos + 8 <= mdia.len() {
                let mlen = u32::from_be_bytes(mdia[mpos..mpos + 4].try_into().ok()?) as usize;
                if mlen < 8 || mpos + mlen > mdia.len() {
                    break;
                }
                let mtag = &mdia[mpos + 4..mpos + 8];
                if mtag == b"mdhd" {
                    let mdhd = &mdia[mpos..mpos + mlen];
                    if mdhd.len() >= 24 && mdhd[8] == 0 {
                        timescale = u32::from_be_bytes(mdhd[20..24].try_into().ok()?);
                    } else if mdhd.len() >= 32 && mdhd[8] == 1 {
                        timescale = u32::from_be_bytes(mdhd[28..32].try_into().ok()?);
                    }
                } else if mtag == b"minf" {
                    let minf = &mdia[mpos + 8..mpos + mlen];
                    let mut ipos = 0usize;
                    while ipos + 8 <= minf.len() {
                        let ilen =
                            u32::from_be_bytes(minf[ipos..ipos + 4].try_into().ok()?) as usize;
                        if ilen < 8 || ipos + ilen > minf.len() {
                            break;
                        }
                        if &minf[ipos + 4..ipos + 8] == b"stbl" {
                            let stbl = &minf[ipos + 8..ipos + ilen];
                            let mut spos = 0usize;
                            while spos + 8 <= stbl.len() {
                                let slen = u32::from_be_bytes(
                                    stbl[spos..spos + 4].try_into().ok()?,
                                ) as usize;
                                if slen < 8 || spos + slen > stbl.len() {
                                    break;
                                }
                                if &stbl[spos + 4..spos + 8] == b"stsd" && slen >= 16 + 36 {
                                    let entry = &stbl[spos + 16..spos + slen];
                                    fourcc.copy_from_slice(&entry[4..8]);
                                    channels =
                                        u16::from_be_bytes(entry[24..26].try_into().ok()?).max(1);
                                }
                                spos += slen;
                            }
                        }
                        ipos += ilen;
                    }
                }
                mpos += mlen;
            }
        }
        pos += len;
    }
    Some(InitAudioMeta {
        timescale: timescale.max(8_000),
        channels,
        fourcc,
    })
}

fn patch_mvhd_duration(mvhd_box: &mut [u8], dur: u64) {
    if mvhd_box.len() < 12 {
        return;
    }
    let ver = mvhd_box[8];
    if ver == 1 && mvhd_box.len() >= 40 {
        mvhd_box[32..40].copy_from_slice(&dur.to_be_bytes());
    } else if ver == 0 && mvhd_box.len() >= 28 {
        mvhd_box[24..28].copy_from_slice(&(dur.min(u64::from(u32::MAX)) as u32).to_be_bytes());
    }
}

fn patch_tkhd_duration(tkhd_box: &mut [u8], dur_in_mvhd_scale: u64) {
    if tkhd_box.len() < 12 {
        return;
    }
    let ver = tkhd_box[8];
    if ver == 1 && tkhd_box.len() >= 44 {
        tkhd_box[36..44].copy_from_slice(&dur_in_mvhd_scale.to_be_bytes());
    } else if ver == 0 && tkhd_box.len() >= 32 {
        let d32 = dur_in_mvhd_scale.min(u64::from(u32::MAX)) as u32;
        tkhd_box[28..32].copy_from_slice(&d32.to_be_bytes());
    }
}

fn rewrite_trak_box(
    trak_body: &[u8],
    dur90k: Option<u64>,
    mvhd_timescale: u64,
    remux_flac: Option<(u32, u16)>,
) -> Vec<u8> {
    let mut inner = Vec::with_capacity(trak_body.len() + 64);
    let mut pos = 0usize;
    let mvhd_dur = dur90k.map(|d| scale_ticks(d, mvhd_timescale));
    while pos + 8 <= trak_body.len() {
        let len = u32::from_be_bytes([
            trak_body[pos],
            trak_body[pos + 1],
            trak_body[pos + 2],
            trak_body[pos + 3],
        ]) as usize;
        if len < 8 || pos + len > trak_body.len() {
            break;
        }
        let tag = &trak_body[pos + 4..pos + 8];
        if tag == b"tkhd" {
            let mut tkhd = trak_body[pos..pos + len].to_vec();
            if let Some(md) = mvhd_dur {
                patch_tkhd_duration(&mut tkhd, md);
            }
            inner.extend_from_slice(&tkhd);
        } else if tag == b"mdia" {
            inner.extend_from_slice(&rewrite_mdia_box(
                &trak_body[pos + 8..pos + len],
                dur90k,
                remux_flac,
            ));
        } else {
            inner.extend_from_slice(&trak_body[pos..pos + len]);
        }
        pos += len;
    }
    let mut out = Vec::with_capacity(8 + inner.len());
    out.put_u32((8 + inner.len()) as u32);
    out.extend_from_slice(b"trak");
    out.extend_from_slice(&inner);
    out
}

fn rewrite_mdia_box(
    mdia_body: &[u8],
    dur90k: Option<u64>,
    remux_flac: Option<(u32, u16)>,
) -> Vec<u8> {
    let mut inner = Vec::with_capacity(mdia_body.len() + 64);
    let mut pos = 0usize;
    while pos + 8 <= mdia_body.len() {
        let len = u32::from_be_bytes([
            mdia_body[pos],
            mdia_body[pos + 1],
            mdia_body[pos + 2],
            mdia_body[pos + 3],
        ]) as usize;
        if len < 8 || pos + len > mdia_body.len() {
            break;
        }
        let tag = &mdia_body[pos + 4..pos + 8];
        if tag == b"mdhd" {
            let mut mdhd = mdia_body[pos..pos + len].to_vec();
            if let Some(d90) = dur90k {
                if mdhd.len() >= 32 && mdhd[8] == 0 {
                    let ts = u64::from(u32::from_be_bytes([
                        mdhd[20], mdhd[21], mdhd[22], mdhd[23],
                    ]));
                    let scaled = if ts > 0 { scale_ticks(d90, ts) } else { d90 };
                    mdhd[24..28]
                        .copy_from_slice(&(scaled.min(u64::from(u32::MAX)) as u32).to_be_bytes());
                } else if mdhd.len() >= 40 && mdhd[8] == 1 {
                    let ts = u64::from(u32::from_be_bytes([
                        mdhd[28], mdhd[29], mdhd[30], mdhd[31],
                    ]));
                    let scaled = if ts > 0 { scale_ticks(d90, ts) } else { d90 };
                    mdhd[32..40].copy_from_slice(&scaled.to_be_bytes());
                }
            }
            inner.extend_from_slice(&mdhd);
        } else if tag == b"minf" && remux_flac.is_some() {
            inner.extend_from_slice(&rewrite_minf_for_flac(
                &mdia_body[pos + 8..pos + len],
                remux_flac.unwrap(),
            ));
        } else {
            inner.extend_from_slice(&mdia_body[pos..pos + len]);
        }
        pos += len;
    }
    let mut out = Vec::with_capacity(8 + inner.len());
    out.put_u32((8 + inner.len()) as u32);
    out.extend_from_slice(b"mdia");
    out.extend_from_slice(&inner);
    out
}

fn rewrite_minf_for_flac(minf_body: &[u8], (rate, channels): (u32, u16)) -> Vec<u8> {
    let mut inner = Vec::with_capacity(minf_body.len() + 64);
    let mut pos = 0usize;
    while pos + 8 <= minf_body.len() {
        let len = u32::from_be_bytes([
            minf_body[pos],
            minf_body[pos + 1],
            minf_body[pos + 2],
            minf_body[pos + 3],
        ]) as usize;
        if len < 8 || pos + len > minf_body.len() {
            break;
        }
        if &minf_body[pos + 4..pos + 8] == b"stbl" {
            inner.extend_from_slice(&rewrite_stbl_for_flac(
                &minf_body[pos + 8..pos + len],
                rate,
                channels,
            ));
        } else {
            inner.extend_from_slice(&minf_body[pos..pos + len]);
        }
        pos += len;
    }
    let mut out = Vec::with_capacity(8 + inner.len());
    out.put_u32((8 + inner.len()) as u32);
    out.extend_from_slice(b"minf");
    out.extend_from_slice(&inner);
    out
}

fn rewrite_stbl_for_flac(stbl_body: &[u8], rate: u32, channels: u16) -> Vec<u8> {
    let mut inner = Vec::with_capacity(stbl_body.len() + 64);
    let mut pos = 0usize;
    while pos + 8 <= stbl_body.len() {
        let len = u32::from_be_bytes([
            stbl_body[pos],
            stbl_body[pos + 1],
            stbl_body[pos + 2],
            stbl_body[pos + 3],
        ]) as usize;
        if len < 8 || pos + len > stbl_body.len() {
            break;
        }
        if &stbl_body[pos + 4..pos + 8] == b"stsd" {
            let flac_entry = G711ToFlacRemuxer::build_flac_sample_entry(
                rate,
                channels,
                FLAC_MAX_BLOCK_SAMPLES as u16,
            );
            let stsd_len = (16 + flac_entry.len()) as u32;
            inner.put_u32(stsd_len);
            inner.extend_from_slice(b"stsd");
            inner.put_u32(0);
            inner.put_u32(1);
            inner.extend_from_slice(&flac_entry);
        } else {
            inner.extend_from_slice(&stbl_body[pos..pos + len]);
        }
        pos += len;
    }
    let mut out = Vec::with_capacity(8 + inner.len());
    out.put_u32((8 + inner.len()) as u32);
    out.extend_from_slice(b"stbl");
    out.extend_from_slice(&inner);
    out
}

fn rewrite_mvex_box(body: &[u8], strip_audio: bool, total_duration_90k: Option<u64>) -> Vec<u8> {
    let mut inner = Vec::with_capacity(body.len() + 20);
    let mut pos = 0usize;
    let mut saw_mehd = false;
    while pos + 8 <= body.len() {
        let len = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]])
            as usize;
        if len < 8 || pos + len > body.len() {
            break;
        }
        let tag = &body[pos + 4..pos + 8];
        if tag == b"mehd" {
            saw_mehd = true;
            let mut mehd = body[pos..pos + len].to_vec();
            if let Some(dur) = total_duration_90k {
                if mehd.len() >= 20 && mehd[8] == 1 {
                    mehd[12..20].copy_from_slice(&dur.to_be_bytes());
                } else if mehd.len() >= 16 {
                    mehd[12..16]
                        .copy_from_slice(&(dur.min(u64::from(u32::MAX)) as u32).to_be_bytes());
                }
            }
            inner.extend_from_slice(&mehd);
        } else if tag == b"trex" {
            let track_id = if pos + 16 <= body.len() {
                u32::from_be_bytes([body[pos + 12], body[pos + 13], body[pos + 14], body[pos + 15]])
            } else {
                1
            };
            if !(strip_audio && track_id == 2) {
                inner.extend_from_slice(&body[pos..pos + len]);
            }
        } else {
            inner.extend_from_slice(&body[pos..pos + len]);
        }
        pos += len;
    }

    if !saw_mehd && let Some(dur) = total_duration_90k {
        let mut mehd = Vec::with_capacity(20);
        mehd.put_u32(20);
        mehd.extend_from_slice(b"mehd");
        mehd.put_u32(0x0100_0000);
        mehd.put_u64(dur);
        mehd.extend_from_slice(&inner);
        inner = mehd;
    }

    let mut out = Vec::with_capacity(8 + inner.len());
    out.put_u32((8 + inner.len()) as u32);
    out.extend_from_slice(b"mvex");
    out.extend_from_slice(&inner);
    out
}

fn trak_is_audio(trak_body: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos + 8 <= trak_body.len() {
        let len = u32::from_be_bytes([
            trak_body[pos],
            trak_body[pos + 1],
            trak_body[pos + 2],
            trak_body[pos + 3],
        ]) as usize;
        if len < 8 || pos + len > trak_body.len() {
            break;
        }
        if &trak_body[pos + 4..pos + 8] == b"mdia" {
            let mdia = &trak_body[pos + 8..pos + len];
            let mut mpos = 0usize;
            while mpos + 8 <= mdia.len() {
                let mlen = u32::from_be_bytes([
                    mdia[mpos],
                    mdia[mpos + 1],
                    mdia[mpos + 2],
                    mdia[mpos + 3],
                ]) as usize;
                if mlen < 8 || mpos + mlen > mdia.len() {
                    break;
                }
                if &mdia[mpos + 4..mpos + 8] == b"hdlr" && mlen >= 20 {
                    return &mdia[mpos + 16..mpos + 20] == b"soun";
                }
                mpos += mlen;
            }
        }
        pos += len;
    }
    false
}

pub(super) struct ParsedMoofForFlac {
    pub(super) mfhd_and_video_body: Vec<u8>,
    pub(super) video_offset_pos_in_body: Option<usize>,
    pub(super) video_ticks: u64,
    pub(super) video_bytes: usize,
    pub(super) audio_bytes: usize,
    pub(super) has_audio: bool,
}

pub(super) fn inspect_moof_for_flac(
    moof_raw: &[u8],
    mdat_payload_len: usize,
    seq_num: u32,
    video_decode_time: u64,
) -> Option<ParsedMoofForFlac> {
    if moof_raw.len() < 16 || &moof_raw[4..8] != b"moof" {
        return None;
    }
    let moof_len = u32::from_be_bytes([moof_raw[0], moof_raw[1], moof_raw[2], moof_raw[3]]) as usize;
    if moof_len < 16 || moof_len > moof_raw.len() {
        return None;
    }

    let moof_body = &moof_raw[8..moof_len];
    let mut new_body = Vec::with_capacity(moof_body.len());
    let mut video_ticks = 0u64;
    let mut video_bytes = 0usize;
    let mut audio_bytes = 0usize;
    let mut has_audio = false;
    let mut video_offset_pos_in_body: Option<usize> = None;

    let mut pos = 0usize;
    while pos + 8 <= moof_body.len() {
        let blen = u32::from_be_bytes([
            moof_body[pos],
            moof_body[pos + 1],
            moof_body[pos + 2],
            moof_body[pos + 3],
        ]) as usize;
        if blen < 8 || pos + blen > moof_body.len() {
            break;
        }
        let btag = &moof_body[pos + 4..pos + 8];
        if btag == b"mfhd" {
            let mut mfhd = moof_body[pos..pos + blen].to_vec();
            if mfhd.len() >= 16 {
                mfhd[12..16].copy_from_slice(&seq_num.to_be_bytes());
            }
            new_body.extend_from_slice(&mfhd);
        } else if btag == b"traf" {
            let traf_slice = &moof_body[pos..pos + blen];
            let (track_id, mut traf_buf, data_off_rel, dur_sum, byte_sum) =
                inspect_and_patch_traf(traf_slice, video_decode_time, 0);
            if track_id == 1 {
                video_ticks = dur_sum;
                video_bytes = byte_sum.min(mdat_payload_len);
                if let Some(rel) = data_off_rel {
                    video_offset_pos_in_body = Some(new_body.len() + rel);
                }
                new_body.append(&mut traf_buf);
            } else if track_id == 2 {
                has_audio = true;
                audio_bytes = byte_sum;
            }
        } else {
            new_body.extend_from_slice(&moof_body[pos..pos + blen]);
        }
        pos += blen;
    }

    if new_body.is_empty() {
        return None;
    }
    Some(ParsedMoofForFlac {
        mfhd_and_video_body: new_body,
        video_offset_pos_in_body,
        video_ticks,
        video_bytes,
        audio_bytes,
        has_audio,
    })
}

pub(super) fn build_flac_moof_and_mdat_prefix(
    parsed: &ParsedMoofForFlac,
    audio_decode_time: u64,
    block_samples: &[u32],
    frame_sizes: &[u32],
    out_audio_bytes: usize,
) -> Vec<u8> {
    let mut audio_traf = Vec::new();
    let mut audio_offset_pos_in_traf = None;
    if !block_samples.is_empty() {
        let trun_len = 24 + block_samples.len() * 8;
        let traf_len = 8 + 20 + 20 + trun_len;
        audio_traf.reserve(traf_len);
        audio_traf.put_u32(traf_len as u32);
        audio_traf.extend_from_slice(b"traf");

        audio_traf.put_u32(20);
        audio_traf.extend_from_slice(b"tfhd");
        audio_traf.put_u32(0x02_0020);
        audio_traf.put_u32(2);
        audio_traf.put_u32(0x0200_0000);

        audio_traf.put_u32(20);
        audio_traf.extend_from_slice(b"tfdt");
        audio_traf.put_u32(0x0100_0000);
        audio_traf.put_u64(audio_decode_time);

        audio_traf.put_u32(trun_len as u32);
        audio_traf.extend_from_slice(b"trun");
        audio_traf.put_u32(0x00_0305);
        audio_traf.put_u32(block_samples.len() as u32);
        audio_offset_pos_in_traf = Some(audio_traf.len());
        audio_traf.put_i32(0);
        audio_traf.put_u32(0x0200_0000);
        for (&dur, &sz) in block_samples.iter().zip(frame_sizes.iter()) {
            audio_traf.put_u32(dur.max(1));
            audio_traf.put_u32(sz);
        }
    }

    let new_moof_total = 8 + parsed.mfhd_and_video_body.len() + audio_traf.len();
    let mut out = Vec::with_capacity(new_moof_total + 8);
    out.put_u32(new_moof_total as u32);
    out.extend_from_slice(b"moof");
    out.extend_from_slice(&parsed.mfhd_and_video_body);
    let audio_traf_base = out.len();
    out.extend_from_slice(&audio_traf);

    if let Some(rel) = parsed.video_offset_pos_in_body {
        let v_pos = 8 + rel;
        let v_off = (new_moof_total + 8) as i32;
        out[v_pos..v_pos + 4].copy_from_slice(&v_off.to_be_bytes());
    }
    if let Some(rel) = audio_offset_pos_in_traf {
        let a_pos = audio_traf_base + rel;
        let a_off = (new_moof_total + 8 + parsed.video_bytes) as i32;
        out[a_pos..a_pos + 4].copy_from_slice(&a_off.to_be_bytes());
    }

    out.put_u32((8 + parsed.video_bytes + out_audio_bytes) as u32);
    out.extend_from_slice(b"mdat");
    out
}

pub(super) fn rewrite_moof_and_mdat_prefix(
    moof_raw: &[u8],
    mdat_payload_len: usize,
    seq_num: u32,
    video_decode_time: u64,
    audio_decode_time: u64,
    strip_audio: bool,
) -> (Vec<u8>, usize, u64, u64, bool, usize) {
    if moof_raw.len() < 16 || &moof_raw[4..8] != b"moof" {
        return (Vec::new(), 0, 0, 0, false, 0);
    }
    let moof_len = u32::from_be_bytes([moof_raw[0], moof_raw[1], moof_raw[2], moof_raw[3]]) as usize;
    if moof_len < 16 || moof_len > moof_raw.len() {
        return (Vec::new(), 0, 0, 0, false, 0);
    }

    let moof_body = &moof_raw[8..moof_len];
    let mut new_moof_body = Vec::with_capacity(moof_body.len());

    let mut video_ticks = 0u64;
    let mut audio_ticks = 0u64;
    let mut video_bytes = 0usize;
    let mut audio_bytes = 0usize;
    let mut has_audio = false;
    let mut video_offset_pos: Option<usize> = None;
    let mut audio_offset_pos: Option<usize> = None;

    let mut pos = 0usize;
    while pos + 8 <= moof_body.len() {
        let blen = u32::from_be_bytes([
            moof_body[pos],
            moof_body[pos + 1],
            moof_body[pos + 2],
            moof_body[pos + 3],
        ]) as usize;
        if blen < 8 || pos + blen > moof_body.len() {
            break;
        }
        let btag = &moof_body[pos + 4..pos + 8];
        if btag == b"mfhd" {
            let mut mfhd = moof_body[pos..pos + blen].to_vec();
            if mfhd.len() >= 16 {
                mfhd[12..16].copy_from_slice(&seq_num.to_be_bytes());
            }
            new_moof_body.extend_from_slice(&mfhd);
        } else if btag == b"traf" {
            let traf_slice = &moof_body[pos..pos + blen];
            let (track_id, mut traf_buf, data_off_rel, dur_sum, byte_sum) =
                inspect_and_patch_traf(traf_slice, video_decode_time, audio_decode_time);
            if track_id == 1 {
                video_ticks = dur_sum;
                video_bytes = byte_sum;
                if let Some(rel) = data_off_rel {
                    video_offset_pos = Some(8 + new_moof_body.len() + rel);
                }
                new_moof_body.append(&mut traf_buf);
            } else if track_id == 2 && !strip_audio {
                has_audio = true;
                audio_ticks = dur_sum;
                audio_bytes = byte_sum;
                if let Some(rel) = data_off_rel {
                    audio_offset_pos = Some(8 + new_moof_body.len() + rel);
                }
                new_moof_body.append(&mut traf_buf);
            }
        } else {
            new_moof_body.extend_from_slice(&moof_body[pos..pos + blen]);
        }
        pos += blen;
    }

    let new_moof_total = 8 + new_moof_body.len();
    let keep_payload_len = if strip_audio {
        video_bytes.min(mdat_payload_len)
    } else if video_bytes + audio_bytes > 0 {
        (video_bytes + audio_bytes).min(mdat_payload_len)
    } else {
        mdat_payload_len
    };

    let mut out = Vec::with_capacity(new_moof_total + 8);
    out.put_u32(new_moof_total as u32);
    out.extend_from_slice(b"moof");
    out.extend_from_slice(&new_moof_body);

    if let Some(vpos) = video_offset_pos {
        let v_off = (new_moof_total + 8) as i32;
        out[vpos..vpos + 4].copy_from_slice(&v_off.to_be_bytes());
    }
    if let Some(apos) = audio_offset_pos {
        let a_off = (new_moof_total + 8 + video_bytes) as i32;
        out[apos..apos + 4].copy_from_slice(&a_off.to_be_bytes());
    }

    out.put_u32((8 + keep_payload_len) as u32);
    out.extend_from_slice(b"mdat");
    (
        out,
        keep_payload_len,
        video_ticks,
        audio_ticks,
        has_audio,
        video_bytes,
    )
}

pub fn rewrite_fmp4_fragment(
    raw: &[u8],
    seq_num: u32,
    video_decode_time: u64,
    audio_decode_time: u64,
    strip_audio: bool,
) -> (Vec<u8>, u64, u64) {
    if raw.len() < 16 || &raw[4..8] != b"moof" {
        return (Vec::new(), 0, 0);
    }
    let moof_len = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if moof_len < 16 || moof_len + 8 > raw.len() {
        return (Vec::new(), 0, 0);
    }
    let mdat_start = moof_len;
    let mdat_len = u32::from_be_bytes([
        raw[mdat_start],
        raw[mdat_start + 1],
        raw[mdat_start + 2],
        raw[mdat_start + 3],
    ]) as usize;
    if mdat_len < 8
        || mdat_start + mdat_len > raw.len()
        || &raw[mdat_start + 4..mdat_start + 8] != b"mdat"
    {
        return (Vec::new(), 0, 0);
    }
    let mdat_payload = &raw[mdat_start + 8..mdat_start + mdat_len];
    let (mut prefix, keep_payload_len, video_ticks, audio_ticks, _, _) =
        rewrite_moof_and_mdat_prefix(
            &raw[..moof_len],
            mdat_payload.len(),
            seq_num,
            video_decode_time,
            audio_decode_time,
            strip_audio,
        );
    if prefix.is_empty() {
        return (Vec::new(), 0, 0);
    }
    prefix.extend_from_slice(&mdat_payload[..keep_payload_len]);
    (prefix, video_ticks, audio_ticks)
}

fn inspect_and_patch_traf(
    traf_box: &[u8],
    video_tfdt: u64,
    audio_tfdt: u64,
) -> (u32, Vec<u8>, Option<usize>, u64, usize) {
    let mut out = traf_box.to_vec();
    let mut track_id = 1u32;
    let mut data_off_rel: Option<usize> = None;
    let mut dur_sum = 0u64;
    let mut byte_sum = 0usize;

    let mut pos = 8usize;
    while pos + 8 <= out.len() {
        let clen = u32::from_be_bytes([out[pos], out[pos + 1], out[pos + 2], out[pos + 3]]) as usize;
        if clen < 8 || pos + clen > out.len() {
            break;
        }
        if &out[pos + 4..pos + 8] == b"tfhd" && clen >= 16 {
            track_id = u32::from_be_bytes([out[pos + 12], out[pos + 13], out[pos + 14], out[pos + 15]]);
            break;
        }
        pos += clen;
    }

    let fallback_dur = if track_id == 1 {
        FALLBACK_VIDEO_SAMPLE_TICKS
    } else {
        FALLBACK_AUDIO_SAMPLE_TICKS
    };

    pos = 8;
    while pos + 8 <= out.len() {
        let clen = u32::from_be_bytes([out[pos], out[pos + 1], out[pos + 2], out[pos + 3]]) as usize;
        if clen < 8 || pos + clen > out.len() {
            break;
        }
        let ctag = [out[pos + 4], out[pos + 5], out[pos + 6], out[pos + 7]];
        if &ctag == b"trun" && clen >= 16 {
            let flags = u32::from_be_bytes([out[pos + 8], out[pos + 9], out[pos + 10], out[pos + 11]])
                & 0x00FF_FFFF;
            let sample_count =
                u32::from_be_bytes([out[pos + 12], out[pos + 13], out[pos + 14], out[pos + 15]])
                    as usize;
            let mut cur = pos + 16;
            if (flags & 0x0001) != 0 && cur + 4 <= pos + clen {
                data_off_rel = Some(cur);
                cur += 4;
            }
            if (flags & 0x0004) != 0 && cur + 4 <= pos + clen {
                if track_id == 1 && sample_count > 0 {
                    out[cur..cur + 4].copy_from_slice(&0x0200_0000u32.to_be_bytes());
                }
                cur += 4;
            }
            for s_idx in 0..sample_count {
                if (flags & 0x0100) != 0 && cur + 4 <= pos + clen {
                    let raw_dur = u32::from_be_bytes([
                        out[cur],
                        out[cur + 1],
                        out[cur + 2],
                        out[cur + 3],
                    ]);
                    let fixed_dur = if raw_dur == 0 {
                        out[cur..cur + 4].copy_from_slice(&fallback_dur.to_be_bytes());
                        fallback_dur
                    } else {
                        raw_dur
                    };
                    dur_sum += u64::from(fixed_dur);
                    cur += 4;
                }
                if (flags & 0x0200) != 0 && cur + 4 <= pos + clen {
                    byte_sum += u32::from_be_bytes([
                        out[cur],
                        out[cur + 1],
                        out[cur + 2],
                        out[cur + 3],
                    ]) as usize;
                    cur += 4;
                }
                if (flags & 0x0400) != 0 && cur + 4 <= pos + clen {
                    if track_id == 1 && s_idx == 0 {
                        out[cur..cur + 4].copy_from_slice(&0x0200_0000u32.to_be_bytes());
                    }
                    cur += 4;
                }
                if (flags & 0x0800) != 0 && cur + 4 <= pos + clen {
                    cur += 4;
                }
            }
        } else if &ctag == b"tfdt" {
            let target_tfdt = if track_id == 1 { video_tfdt } else { audio_tfdt };
            let ver = out[pos + 8];
            if ver == 1 && clen >= 20 {
                out[pos + 12..pos + 20].copy_from_slice(&target_tfdt.to_be_bytes());
            } else if ver == 0 && clen >= 16 {
                let t32 = target_tfdt.min(u64::from(u32::MAX)) as u32;
                out[pos + 12..pos + 16].copy_from_slice(&t32.to_be_bytes());
            }
        }
        pos += clen;
    }

    (track_id, out, data_off_rel, dur_sum, byte_sum)
}
