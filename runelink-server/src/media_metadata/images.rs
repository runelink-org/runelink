//! JPEG, PNG, GIF, and WebP images.

use std::{io, ops::Range};

use super::{Media, invalid};

pub fn clean_jpeg(media: &mut Media) -> io::Result<()> {
    let mut at = 0;
    while let Some(marker) = next_jpeg_marker(media, at)? {
        media.zero(at..marker.start)?;
        at = marker.end;
        match marker.code {
            // Starts an image
            0xD8 => {}
            // Ends one. Others may follow, such as a map of the brightness for
            // HDR screens. Some phones add a short video instead.
            0xD9 => {
                let next = media.find(at, |byte| byte != 0)?;
                at = next.unwrap_or(media.len);
                let start = media.read(at..media.len.min(at + 3))?;
                if start != [0xFF, 0xD8, 0xFF] {
                    break;
                }
            }
            code => {
                // A file that ends early can still be shown
                if at + 2 > media.len {
                    break;
                }
                let size = u64::from(u16::from_be_bytes(media.array(at)?));
                if size < 2 {
                    return Err(invalid("A JPEG segment is too short"));
                }
                let end = (at + size).min(media.len);
                clean_jpeg_segment(media, code, at + 2, end)?;
                at = end;
                // Image data follows, up to the next marker
                if code == 0xDA {
                    at = next_jpeg_marker(media, at)?
                        .map_or(media.len, |marker| marker.start);
                }
            }
        }
    }
    media.zero(at..media.len)
}

struct JpegMarker {
    start: u64,
    code: u8,
    end: u64,
}

fn next_jpeg_marker(
    media: &mut Media,
    mut at: u64,
) -> io::Result<Option<JpegMarker>> {
    while let Some(start) = media.find(at, |byte| byte == 0xFF)? {
        // Any number of 0xFF can come before the code
        let Some(code_at) = media.find(start, |byte| byte != 0xFF)? else {
            break;
        };
        at = code_at + 1;
        let code = media.read(code_at..at)?[0];
        // Others are part of image data
        if matches!(code, 0xC0..=0xCF | 0xD8..=0xFE) {
            return Ok(Some(JpegMarker {
                start,
                code,
                end: at,
            }));
        }
    }
    Ok(None)
}

fn clean_jpeg_segment(
    media: &mut Media,
    code: u8,
    start: u64,
    end: u64,
) -> io::Result<()> {
    let id = media.read(start..end.min(start + 28))?;
    let has_id = |ids: &[&[u8]]| ids.iter().any(|known| id.starts_with(known));
    match code {
        // Without the thumbnail, which may show more than the image, and its
        // size
        0xE0 if has_id(&[b"JFIF\0"]) => media.zero((start + 12).min(end)..end),
        0xE1 if has_id(&[b"Exif\0\0"]) => {
            let exif = media.cleaned_exif(start + 6..end)?;
            media.overwrite(start + 6..end, &exif)
        }
        // Colors, where other images in the file are, and how to show them on
        // HDR screens
        0xE2 if has_id(&[
            b"ICC_PROFILE\0",
            b"MPF\0",
            b"urn:iso:std:iso:ts:21496:-1\0",
        ]) =>
        {
            Ok(())
        }
        // Colors
        0xEE if has_id(&[b"Adobe"]) => Ok(()),
        // Other application data, and comments
        0xE0..=0xEF | 0xFE => media.zero(start..end),
        _ => Ok(()),
    }
}

pub fn clean_png(media: &mut Media) -> io::Result<()> {
    let mut at = 8;
    while at + 8 <= media.len {
        let size = u32::from_be_bytes(media.array(at)?);
        let kind: [u8; 4] = media.array(at + 4)?;
        // A file that ends early can still be shown
        let start = at + 8;
        let end = (start + u64::from(size)).min(media.len);
        at = end + 4;
        match &kind {
            b"IEND" => break,
            // The last two are of a draft of the format
            b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" | b"iCCP" | b"sBIT"
            | b"pHYs" | b"bKGD" | b"hIST" | b"sPLT" | b"acTL" | b"fcTL"
            | b"fdAT" | b"cICP" | b"mDCV" | b"cLLI" | b"mDCv" | b"cLLi" => {
                continue;
            }
            _ if kind[0].is_ascii_uppercase() => continue,
            _ => {}
        }
        let (kind, content) = if &kind == b"eXIf" {
            (kind, media.cleaned_exif(start..end)?.to_vec())
        } else {
            // A private chunk, which programs ignore
            (*b"nuLl", Vec::new())
        };
        media.write(start - 4, &kind)?;
        media.overwrite(start..end, &content)?;
        let chunk = kind
            .into_iter()
            .chain(content)
            .chain(std::iter::repeat(0))
            .take((end - start) as usize + 4);
        media.write(end, &png_checksum(chunk).to_be_bytes())?;
    }
    media.zero(at..media.len)
}

/// The CRC-32 of a chunk's kind and content.
pub fn png_checksum(bytes: impl Iterator<Item = u8>) -> u32 {
    !bytes.fold(u32::MAX, |checksum, byte| {
        (0..8).fold(checksum ^ u32::from(byte), |checksum, _| {
            (checksum >> 1) ^ (0xEDB8_8320 * (checksum & 1))
        })
    })
}

pub fn clean_gif(media: &mut Media) -> io::Result<()> {
    let mut at = 10;
    if at < media.len {
        at = 13 + gif_colors_size(media, at)?;
    }
    while at < media.len {
        let [kind] = media.array(at)?;
        at += 1;
        match kind {
            // Some programs add it between others
            0 => {}
            // A frame
            b',' if at + 9 <= media.len => {
                at += 9 + gif_colors_size(media, at + 8)?;
                at = gif_blocks_end(media, at + 1)?;
            }
            b'!' if at < media.len => {
                let label_at = at;
                let start = at + 1;
                at = gif_blocks_end(media, start)?;
                let id = media.read(label_at..at.min(label_at + 13))?;
                let is_kept = match id.as_slice() {
                    // How to show the next frame
                    [0xF9, ..] => true,
                    // How often to repeat the animation, and colors
                    [0xFF, 11, id @ ..] => {
                        [b"NETSCAPE2.0", b"ANIMEXTS1.0", b"ICCRGBG1012"]
                            .iter()
                            .any(|known| id == *known)
                    }
                    _ => false,
                };
                if !is_kept {
                    media.write(label_at, &[0xFE])?;
                    empty_gif_blocks(media, start..at)?;
                }
            }
            // The end, or something that can't be shown
            _ => {
                at -= u64::from(kind != b';');
                break;
            }
        }
    }
    media.zero(at.min(media.len)..media.len)
}

/// The size of the color table that the flags at a position tell of.
fn gif_colors_size(media: &mut Media, flags_at: u64) -> io::Result<u64> {
    let [flags] = media.array(flags_at)?;
    Ok(if flags & 0x80 == 0 {
        0
    } else {
        3 << ((flags & 7) + 1)
    })
}

/// Where blocks end, each of which starts with its size. The last has none. A
/// file that ends early can still be shown.
fn gif_blocks_end(media: &mut Media, mut at: u64) -> io::Result<u64> {
    while at < media.len {
        let [size] = media.array(at)?;
        at += 1 + u64::from(size);
        if size == 0 {
            break;
        }
    }
    Ok(at.min(media.len))
}

/// Overwrite blocks with others that only have zeros. Their sizes can't stay,
/// since for XMP data they are part of its text.
fn empty_gif_blocks(media: &mut Media, range: Range<u64>) -> io::Result<()> {
    media.zero(range.clone())?;
    let mut at = range.start;
    // The last byte ends them
    while at + 1 < range.end {
        let left = range.end - 1 - at;
        // Not all but one, as a block without a size would end them early
        let size = if left == 257 { 255 } else { left.min(256) };
        media.write(at, &[(size - 1) as u8])?;
        at += size;
    }
    Ok(())
}

pub fn clean_webp(media: &mut Media) -> io::Result<()> {
    let mut at = 12;
    while at + 8 <= media.len {
        let kind: [u8; 4] = media.array(at)?;
        let size = u32::from_le_bytes(media.array(at + 4)?);
        // The file may end early, or have something else after the image
        let start = at + 8;
        let end = (start + u64::from(size)).min(media.len);
        match &kind {
            b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP" => {}
            b"VP8X" => {
                // No longer has XMP data
                let [flags] = media.array(start)?;
                media.write(start, &[flags & !0x04])?;
            }
            b"EXIF" => {
                let exif = media.cleaned_exif(start..end)?;
                media.overwrite(start..end, &exif)?;
            }
            _ => {
                // Programs ignore it
                media.write(at, b"JUNK")?;
                media.zero(start..end)?;
            }
        }
        // Chunks have an even size
        at = end + end % 2;
    }
    media.zero(at..media.len)
}
