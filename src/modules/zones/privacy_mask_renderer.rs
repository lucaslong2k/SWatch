use bytes::Bytes;
use jpeg_encoder::{ColorType, Encoder};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;

use crate::utils::api_response::AppError;
use crate::utils::polygon_math::{NormPoint, point_in_polygon, polygon_pixel_bounds};

/// Applies solid `#000000` redaction onto enabled `privacy_mask` polygons over JPEG bytes.
/// Uses a zero-copy fast path (`0` CPU decode/encode overhead) when `masks` is empty.
pub fn apply_privacy_masks_to_jpeg(
    jpeg_bytes: &[u8],
    masks: &[Vec<NormPoint>],
) -> Result<Bytes, AppError> {
    if masks.is_empty() {
        return Ok(Bytes::copy_from_slice(jpeg_bytes));
    }

    let mut decoder = JpegDecoder::new(jpeg_bytes);
    decoder
        .decode_headers()
        .map_err(|e| AppError::Internal(format!("Lỗi đọc header ảnh JPEG: {e:?}")))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| AppError::Internal("Không đọc được kích thước ảnh JPEG".into()))?;
    let colorspace = decoder.get_options().jpeg_get_out_colorspace();

    let mut pixels = decoder
        .decode()
        .map_err(|e| AppError::Internal(format!("Lỗi giải mã JPEG privacy mask: {e:?}")))?;

    let (mut rgb_buf, out_w, out_h) = match colorspace {
        ColorSpace::RGB => (pixels, width, height),
        ColorSpace::RGBA => {
            let mut rgb = Vec::with_capacity(width * height * 3);
            for chunk in pixels.as_chunks::<4>().0 {
                rgb.extend_from_slice(&chunk[..3]);
            }
            (rgb, width, height)
        }
        ColorSpace::Luma => {
            let mut rgb = Vec::with_capacity(width * height * 3);
            for &g in &pixels {
                rgb.extend_from_slice(&[g, g, g]);
            }
            (rgb, width, height)
        }
        _ => {
            // Ensure decoded buffer has at least RGB length or handle YCbCr -> already decoded to RGB by zune-jpeg default
            if pixels.len() == width * height {
                let mut rgb = Vec::with_capacity(width * height * 3);
                for &g in &pixels {
                    rgb.extend_from_slice(&[g, g, g]);
                }
                (rgb, width, height)
            } else {
                pixels.resize(width * height * 3, 0);
                (pixels, width, height)
            }
        }
    };

    for poly in masks {
        let Some((x0, x1, y0, y1)) = polygon_pixel_bounds(poly, out_w, out_h) else {
            continue;
        };
        for py in y0..y1 {
            let ny = (py as f64 + 0.5) / out_h as f64;
            for px in x0..x1 {
                let nx = (px as f64 + 0.5) / out_w as f64;
                if point_in_polygon(nx, ny, poly) {
                    let idx = (py * out_w + px) * 3;
                    if idx + 2 < rgb_buf.len() {
                        rgb_buf[idx] = 0;
                        rgb_buf[idx + 1] = 0;
                        rgb_buf[idx + 2] = 0;
                    }
                }
            }
        }
    }

    let mut encoded = Vec::with_capacity(jpeg_bytes.len().max(8192));
    let encoder = Encoder::new(&mut encoded, 85);
    encoder
        .encode(&rgb_buf, out_w as u16, out_h as u16, ColorType::Rgb)
        .map_err(|e| AppError::Internal(format!("Lỗi nén JPEG privacy mask: {e:?}")))?;
    Ok(Bytes::from(encoded))
}
