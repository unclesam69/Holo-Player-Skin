//! Pure `#![no_std]` embedded PNG and JPEG texture decoder for `.glb` / `.vrm` materials.
//!
//! Zero `std` and zero OS/CRT imports: uses `miniz_oxide` (alloc-only inflate) for PNG `IDAT`
//! streams and `zune-jpeg` (`default-features = false`, scalar `no_std`) for baseline and
//! progressive JPEGs. Decoded textures larger than [`MAX_TEX_DIM`] in either dimension are
//! box-filtered down on load to keep memory small and cache-friendly during 60 FPS rasterization.

use alloc::vec;
use alloc::vec::Vec;

use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

/// Maximum texture width or height kept in memory after decoding.
pub const MAX_TEX_DIM: u32 = 512;
/// Hard safety limit on raw encoded image dimensions to avoid OOM on corrupt inputs.
const MAX_RAW_DIM: u32 = 16_384;
/// Hard safety limit on inflated PNG scanline buffer size (128 MiB).
const MAX_PNG_INFLATE_BYTES: usize = 128 * 1024 * 1024;

/// Decoded RGBA8 texture image ready for CPU UV sampling.
#[derive(Clone, Debug)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

/// Decodes an embedded PNG or JPEG byte slice into RGBA8 pixels, automatically downsampling
/// images larger than [`MAX_TEX_DIM`] × [`MAX_TEX_DIM`].
pub fn decode_image_rgba8(bytes: &[u8]) -> Option<DecodedTexture> {
    let raw = if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png_rgba8(bytes)?
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        decode_jpeg_rgba8(bytes)?
    } else {
        return None;
    };

    if raw.width == 0 || raw.height == 0 || raw.pixels.len() != (raw.width as usize) * (raw.height as usize) {
        return None;
    }

    if raw.width > MAX_TEX_DIM || raw.height > MAX_TEX_DIM {
        Some(downsample_box(&raw, MAX_TEX_DIM))
    } else {
        Some(raw)
    }
}

/// Box-filter downsamples `src` so both dimensions are `<= max_dim`, preserving aspect ratio.
pub fn downsample_box(src: &DecodedTexture, max_dim: u32) -> DecodedTexture {
    let sw = src.width.max(1);
    let sh = src.height.max(1);
    let max_dim = max_dim.max(1);
    if sw <= max_dim && sh <= max_dim {
        return src.clone();
    }

    let (dw, dh) = if sw >= sh {
        let dw = max_dim;
        let dh = (((sh as u64) * (max_dim as u64) + (sw as u64 / 2)) / (sw as u64))
            .clamp(1, max_dim as u64) as u32;
        (dw, dh)
    } else {
        let dh = max_dim;
        let dw = (((sw as u64) * (max_dim as u64) + (sh as u64 / 2)) / (sh as u64))
            .clamp(1, max_dim as u64) as u32;
        (dw, dh)
    };

    let mut out = vec![[0u8; 4]; (dw as usize) * (dh as usize)];
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let dw_u = dw as usize;
    let dh_u = dh as usize;

    for dy in 0..dh_u {
        let sy0 = (dy * sh_u) / dh_u;
        let sy1 = (((dy + 1) * sh_u) / dh_u).max(sy0 + 1).min(sh_u);
        for dx in 0..dw_u {
            let sx0 = (dx * sw_u) / dw_u;
            let sx1 = (((dx + 1) * sw_u) / dw_u).max(sx0 + 1).min(sw_u);
            let mut r = 0u32;
            let mut g = 0u32;
            let mut b = 0u32;
            let mut a = 0u32;
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                let row = sy * sw_u;
                for sx in sx0..sx1 {
                    let p = src.pixels[row + sx];
                    r += p[0] as u32;
                    g += p[1] as u32;
                    b += p[2] as u32;
                    a += p[3] as u32;
                    cnt += 1;
                }
            }
            let half = cnt / 2;
            out[dy * dw_u + dx] = [
                ((r + half) / cnt) as u8,
                ((g + half) / cnt) as u8,
                ((b + half) / cnt) as u8,
                ((a + half) / cnt) as u8,
            ];
        }
    }

    DecodedTexture {
        width: dw,
        height: dh,
        pixels: out,
    }
}

// -------------------------------------------------------------------------------------------------
// JPEG decoder (via zune-jpeg in pure no_std scalar mode)
// -------------------------------------------------------------------------------------------------

fn decode_jpeg_rgba8(bytes: &[u8]) -> Option<DecodedTexture> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(MAX_RAW_DIM as usize)
        .set_max_height(MAX_RAW_DIM as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let (w, h) = decoder.dimensions()?;
    if w == 0 || h == 0 || w > MAX_RAW_DIM as usize || h > MAX_RAW_DIM as usize {
        return None;
    }
    let raw = decoder.decode().ok()?;
    let count = w.checked_mul(h)?;
    let cs = decoder.output_colorspace().unwrap_or(ColorSpace::RGBA);

    let mut pixels = Vec::with_capacity(count);
    match cs {
        ColorSpace::RGBA => {
            if raw.len() < count * 4 {
                return None;
            }
            for px in raw[..count * 4].chunks_exact(4) {
                pixels.push([px[0], px[1], px[2], px[3]]);
            }
        }
        ColorSpace::RGB => {
            if raw.len() < count * 3 {
                return None;
            }
            for px in raw[..count * 3].chunks_exact(3) {
                pixels.push([px[0], px[1], px[2], 255]);
            }
        }
        ColorSpace::Luma => {
            if raw.len() < count {
                return None;
            }
            for &g in &raw[..count] {
                pixels.push([g, g, g, 255]);
            }
        }
        ColorSpace::LumaA => {
            if raw.len() < count * 2 {
                return None;
            }
            for px in raw[..count * 2].chunks_exact(2) {
                pixels.push([px[0], px[0], px[0], px[1]]);
            }
        }
        _ => {
            // Fallback: try interpreting by byte stride.
            if raw.len() == count * 4 {
                for px in raw.chunks_exact(4) {
                    pixels.push([px[0], px[1], px[2], px[3]]);
                }
            } else if raw.len() == count * 3 {
                for px in raw.chunks_exact(3) {
                    pixels.push([px[0], px[1], px[2], 255]);
                }
            } else if raw.len() == count {
                for &g in &raw {
                    pixels.push([g, g, g, 255]);
                }
            } else {
                return None;
            }
        }
    }

    Some(DecodedTexture {
        width: w as u32,
        height: h as u32,
        pixels,
    })
}

// -------------------------------------------------------------------------------------------------
// Pure no_std PNG decoder (IHDR, PLTE, tRNS, IDAT, IEND; filters 0..4; Adam7)
// -------------------------------------------------------------------------------------------------

#[inline]
fn rd_u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn rd_u16_be(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn unfilter_scanline(filter: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> bool {
    match filter {
        0 => true,
        1 => {
            for i in bpp..cur.len() {
                cur[i] = cur[i].wrapping_add(cur[i - bpp]);
            }
            true
        }
        2 => {
            if !prev.is_empty() {
                for i in 0..cur.len() {
                    cur[i] = cur[i].wrapping_add(prev[i]);
                }
            }
            true
        }
        3 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                let up = if !prev.is_empty() { prev[i] as u16 } else { 0 };
                cur[i] = cur[i].wrapping_add(((left + up) >> 1) as u8);
            }
            true
        }
        4 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] } else { 0 };
                let up = if !prev.is_empty() { prev[i] } else { 0 };
                let up_left = if i >= bpp && !prev.is_empty() { prev[i - bpp] } else { 0 };
                cur[i] = cur[i].wrapping_add(paeth(left, up, up_left));
            }
            true
        }
        _ => false,
    }
}

fn unpack_sample_subbyte(row: &[u8], x: usize, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => (row[x >> 3] >> (7 - (x & 7))) & 1,
        2 => (row[x >> 2] >> (6 - ((x & 3) << 1))) & 3,
        4 => (row[x >> 1] >> (4 - ((x & 1) << 2))) & 15,
        _ => 0,
    }
}

#[inline]
fn scale_subbyte_gray(v: u8, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => if v != 0 { 255 } else { 0 },
        2 => v * 85,
        4 => v * 17,
        _ => v,
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_scanline_pixels(
    row: &[u8],
    row_w: usize,
    color_type: u8,
    bit_depth: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    mut emit: impl FnMut(usize, [u8; 4]),
) {
    match color_type {
        0 => {
            // Grayscale
            let trns_gray = if trns.len() >= 2 { rd_u16_be(trns, 0) } else { None };
            match bit_depth {
                1 | 2 | 4 => {
                    for x in 0..row_w {
                        let raw = unpack_sample_subbyte(row, x, bit_depth);
                        let a = if trns_gray == Some(raw as u16) { 0 } else { 255 };
                        let g = scale_subbyte_gray(raw, bit_depth);
                        emit(x, [g, g, g, a]);
                    }
                }
                8 => {
                    for x in 0..row_w {
                        let g = row[x];
                        let a = if trns_gray == Some(g as u16) { 0 } else { 255 };
                        emit(x, [g, g, g, a]);
                    }
                }
                16 => {
                    for x in 0..row_w {
                        let raw = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                        let g = row[x * 2];
                        let a = if trns_gray == Some(raw) { 0 } else { 255 };
                        emit(x, [g, g, g, a]);
                    }
                }
                _ => {}
            }
        }
        2 => {
            // Truecolor RGB
            let trns_rgb = if trns.len() >= 6 {
                Some([
                    rd_u16_be(trns, 0).unwrap_or(0),
                    rd_u16_be(trns, 2).unwrap_or(0),
                    rd_u16_be(trns, 4).unwrap_or(0),
                ])
            } else {
                None
            };
            match bit_depth {
                8 => {
                    for x in 0..row_w {
                        let r = row[x * 3];
                        let g = row[x * 3 + 1];
                        let b = row[x * 3 + 2];
                        let a = if trns_rgb == Some([r as u16, g as u16, b as u16]) { 0 } else { 255 };
                        emit(x, [r, g, b, a]);
                    }
                }
                16 => {
                    for x in 0..row_w {
                        let o = x * 6;
                        let r16 = u16::from_be_bytes([row[o], row[o + 1]]);
                        let g16 = u16::from_be_bytes([row[o + 2], row[o + 3]]);
                        let b16 = u16::from_be_bytes([row[o + 4], row[o + 5]]);
                        let a = if trns_rgb == Some([r16, g16, b16]) { 0 } else { 255 };
                        emit(x, [row[o], row[o + 2], row[o + 4], a]);
                    }
                }
                _ => {}
            }
        }
        3 => {
            // Indexed (PLTE + optional tRNS)
            for x in 0..row_w {
                let idx = if bit_depth < 8 {
                    unpack_sample_subbyte(row, x, bit_depth) as usize
                } else {
                    row[x] as usize
                };
                let rgb = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                let a = trns.get(idx).copied().unwrap_or(255);
                emit(x, [rgb[0], rgb[1], rgb[2], a]);
            }
        }
        4 => {
            // Grayscale + Alpha
            match bit_depth {
                8 => {
                    for x in 0..row_w {
                        let g = row[x * 2];
                        let a = row[x * 2 + 1];
                        emit(x, [g, g, g, a]);
                    }
                }
                16 => {
                    for x in 0..row_w {
                        let g = row[x * 4];
                        let a = row[x * 4 + 2];
                        emit(x, [g, g, g, a]);
                    }
                }
                _ => {}
            }
        }
        6 => {
            // RGBA
            match bit_depth {
                8 => {
                    for x in 0..row_w {
                        let o = x * 4;
                        emit(x, [row[o], row[o + 1], row[o + 2], row[o + 3]]);
                    }
                }
                16 => {
                    for x in 0..row_w {
                        let o = x * 8;
                        emit(x, [row[o], row[o + 2], row[o + 4], row[o + 6]]);
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn decode_png_rgba8(bytes: &[u8]) -> Option<DecodedTexture> {
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut have_ihdr = false;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();

    while pos + 12 <= bytes.len() {
        let len = rd_u32_be(bytes, pos)? as usize;
        let kind = bytes.get(pos + 4..pos + 8)?;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > bytes.len() {
            break;
        }
        let data = &bytes[data_start..data_end];
        pos = data_end + 4; // skip 4-byte CRC

        match kind {
            b"IHDR" => {
                if data.len() < 13 {
                    return None;
                }
                width = rd_u32_be(data, 0)?;
                height = rd_u32_be(data, 4)?;
                bit_depth = data[8];
                color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                interlace = data[12];
                if compression != 0 || filter != 0 || (interlace != 0 && interlace != 1) {
                    return None;
                }
                have_ihdr = true;
            }
            b"PLTE" => {
                palette.clear();
                for entry in data.chunks_exact(3) {
                    palette.push([entry[0], entry[1], entry[2]]);
                }
            }
            b"tRNS" => {
                trns.clear();
                trns.extend_from_slice(data);
            }
            b"IDAT" => {
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if !have_ihdr || width == 0 || height == 0 || width > MAX_RAW_DIM || height > MAX_RAW_DIM || idat.is_empty() {
        return None;
    }

    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth {
        return None;
    }

    let bits_per_pixel = channels * (bit_depth as usize);
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let w = width as usize;
    let h = height as usize;
    let total_pixels = w.checked_mul(h)?;

    let row_bytes_full = (w.checked_mul(bits_per_pixel)?).div_ceil(8);
    let est_raw = h.checked_mul(row_bytes_full + 1)?.saturating_mul(2).min(MAX_PNG_INFLATE_BYTES);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&idat, est_raw.max(65_536)).ok()?;

    let mut pixels = vec![[0u8; 4]; total_pixels];

    if interlace == 0 {
        let stride = row_bytes_full + 1;
        if raw.len() < h.checked_mul(stride)? {
            return None;
        }
        let mut prev = Vec::new();
        let mut cur = vec![0u8; row_bytes_full];
        for y in 0..h {
            let line = &raw[y * stride..(y + 1) * stride];
            let filter = line[0];
            cur.copy_from_slice(&line[1..]);
            if !unfilter_scanline(filter, &mut cur, &prev, bpp) {
                return None;
            }
            let dst_row = y * w;
            decode_scanline_pixels(&cur, w, color_type, bit_depth, &palette, &trns, |x, px| {
                pixels[dst_row + x] = px;
            });
            prev.clear();
            prev.extend_from_slice(&cur);
        }
    } else {
        // Adam7 interlaced PNG
        const PASSES: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut offset = 0usize;
        for &(x0, y0, dx, dy) in &PASSES {
            if x0 >= w || y0 >= h {
                continue;
            }
            let pw = (w - x0).div_ceil(dx);
            let ph = (h - y0).div_ceil(dy);
            let prow_bytes = (pw * bits_per_pixel).div_ceil(8);
            let pstride = prow_bytes + 1;
            if offset + ph * pstride > raw.len() {
                return None;
            }
            let mut prev = Vec::new();
            let mut cur = vec![0u8; prow_bytes];
            for py in 0..ph {
                let line = &raw[offset..offset + pstride];
                offset += pstride;
                let filter = line[0];
                cur.copy_from_slice(&line[1..]);
                if !unfilter_scanline(filter, &mut cur, &prev, bpp) {
                    return None;
                }
                let dst_y = y0 + py * dy;
                decode_scanline_pixels(&cur, pw, color_type, bit_depth, &palette, &trns, |px_i, px| {
                    let dst_x = x0 + px_i * dx;
                    pixels[dst_y * w + dst_x] = px;
                });
                prev.clear();
                prev.extend_from_slice(&cur);
            }
        }
    }

    Some(DecodedTexture {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
pub fn encode_test_png_rgba(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut out, b"IHDR", &ihdr);

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for y in 0..height as usize {
        raw.push(0); // filter None
        for x in 0..width as usize {
            raw.extend_from_slice(&pixels[y * width as usize + x]);
        }
    }
    let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rgba_png_and_preserves_alpha() {
        let px = vec![
            [255, 20, 40, 255],
            [20, 220, 60, 0],
            [30, 80, 240, 255],
            [250, 200, 10, 128],
        ];
        let png = encode_test_png_rgba(2, 2, &px);
        let dec = decode_image_rgba8(&png).expect("valid RGBA PNG should decode");
        assert_eq!(dec.width, 2);
        assert_eq!(dec.height, 2);
        assert_eq!(dec.pixels, px);
    }

    #[test]
    fn downsamples_oversized_textures_to_max_512() {
        let src = DecodedTexture {
            width: 1024,
            height: 512,
            pixels: vec![[200, 100, 50, 255]; 1024 * 512],
        };
        let ds = downsample_box(&src, MAX_TEX_DIM);
        assert_eq!(ds.width, 512);
        assert_eq!(ds.height, 256);
        assert_eq!(ds.pixels[0], [200, 100, 50, 255]);
    }
}
