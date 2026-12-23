//! Minimal 1-bit grayscale PNG writer. Black pixels are 0, white is 1.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::io::Write;

pub fn encode_1bit_png(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("PNG size must be positive".into());
    }
    if pixels.len() != (width as usize) * (height as usize) {
        return Err("pixel buffer does not match PNG size".into());
    }
    let row_bytes = ((width as usize) + 7) / 8;
    let mut raw = Vec::with_capacity((row_bytes + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0); // filter None
        for xb in 0..row_bytes {
            let mut byte = 0u8;
            for bit in 0..8 {
                let x = xb * 8 + bit;
                let white = if x < width as usize {
                    pixels[y * width as usize + x] != 0
                } else {
                    true
                };
                if white {
                    byte |= 0x80 >> bit;
                }
            }
            raw.push(byte);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).map_err(|e| format!("png compress: {e}"))?;
    let compressed = encoder.finish().map_err(|e| format!("png compress finish: {e}"))?;

    let mut out = Vec::new();
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    write_chunk(&mut out, b"IHDR", &{
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[1, 0, 0, 0, 0]); // 1-bit grayscale
        ihdr
    });
    write_chunk(&mut out, b"IDAT", &compressed);
    write_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

pub fn decode_png_luma(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < 8 || &bytes[..8] != [137, 80, 78, 71, 13, 10, 26, 10] {
        return Err("not a PNG".into());
    }
    let mut offset = 8;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color = 0u8;
    let mut idat = Vec::new();
    while offset + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        let start = offset + 8;
        let end = start + len;
        if end + 4 > bytes.len() {
            return Err("truncated PNG".into());
        }
        let data = &bytes[start..end];
        match kind {
            b"IHDR" if data.len() >= 13 => {
                width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                bit_depth = data[8];
                color = data[9];
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        offset = end + 4;
    }
    if width == 0 || height == 0 {
        return Err("PNG missing IHDR".into());
    }
    let mut decoder = flate2::read::ZlibDecoder::new(idat.as_slice());
    let mut raw = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut raw).map_err(|e| format!("png inflate: {e}"))?;
    let mut pixels = vec![255u8; (width * height) as usize];
    match (bit_depth, color) {
        (1, 0) => {
            let row_bytes = ((width as usize) + 7) / 8;
            if raw.len() < (row_bytes + 1) * height as usize {
                return Err("PNG image data too short".into());
            }
            for y in 0..height as usize {
                let row = &raw[y * (row_bytes + 1) + 1..y * (row_bytes + 1) + 1 + row_bytes];
                for x in 0..width as usize {
                    let byte = row[x / 8];
                    let white = (byte & (0x80 >> (x % 8))) != 0;
                    pixels[y * width as usize + x] = if white { 255 } else { 0 };
                }
            }
        }
        (8, 0) => {
            let stride = 1 + width as usize;
            for y in 0..height as usize {
                for x in 0..width as usize {
                    pixels[y * width as usize + x] = raw[y * stride + 1 + x];
                }
            }
        }
        (8, 2) => {
            let stride = 1 + width as usize * 3;
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let i = y * stride + 1 + x * 3;
                    let yv = (raw[i] as u16 * 30 + raw[i + 1] as u16 * 59 + raw[i + 2] as u16 * 11) / 100;
                    pixels[y * width as usize + x] = yv as u8;
                }
            }
        }
        (8, 6) => {
            let stride = 1 + width as usize * 4;
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let i = y * stride + 1 + x * 4;
                    let yv = (raw[i] as u16 * 30 + raw[i + 1] as u16 * 59 + raw[i + 2] as u16 * 11) / 100;
                    pixels[y * width as usize + x] = yv as u8;
                }
            }
        }
        _ => return Err(format!("unsupported PNG format depth={bit_depth} color={color}")),
    }
    Ok((width, height, pixels))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xffff_ffff, kind);
    crc = crc32_update(crc, data) ^ 0xffff_ffff;
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xedb8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_1bit_png_dimensions() {
        let w = 306u32;
        let h = 991u32;
        let mut pixels = vec![255u8; (w * h) as usize];
        pixels[0] = 0;
        pixels[(w * h - 1) as usize] = 0;
        let png = encode_1bit_png(w, h, &pixels).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let (dw, dh, decoded) = decode_png_luma(&png).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded[0], 0);
        assert_eq!(decoded[1], 255);
        assert_eq!(decoded[(w * h - 1) as usize], 0);
        // IHDR bit depth is 1.
        assert_eq!(png[24], 1);
    }
}
