//! HEIF and AVIF images, and MP4 and QuickTime videos. All of them consist of
//! boxes, which can contain others.

use std::{collections::HashMap, io, ops::Range};

use super::{BUFFER_SIZE, Media, invalid, oriented_exif};

/// Far more than real files have, which keeps the list of them small.
const MAX_BOXES: usize = 1 << 18;

struct MediaBox {
    start: u64,
    kind: [u8; 4],
    body: Range<u64>,
}

/// Whether a file starts with a box of an image or video, and so with its size,
/// which text can't be mistaken for.
pub fn is_start(start: &[u8], len: u64) -> bool {
    let [a, b, c, d, kind @ ..] = start else {
        return false;
    };
    // Old QuickTime videos don't start with `ftyp`
    let kinds: [&[u8]; 11] = [
        b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip", b"junk", b"pnot",
        b"PICT", b"udta", b"uuid",
    ];
    u64::from(u32::from_be_bytes([*a, *b, *c, *d])) <= len
        && kinds.iter().any(|known| kind.starts_with(known))
}

pub fn clean(media: &mut Media) -> io::Result<()> {
    // Raw photos of Canon cameras need their metadata to be shown, and audio
    // files keep their title, artist, and cover
    if media.len >= 12
        && [*b"crx ", *b"M4A ", *b"M4B "].contains(&media.array(8)?)
    {
        return Ok(());
    }
    let mut boxes = Vec::new();
    let mut at = 0;
    while let Some(part) = read_box(media, at..media.len)? {
        at = part.body.end;
        push_box(&mut boxes, part)?;
    }
    let mut is_visual = false;
    for part in &boxes {
        is_visual |= match &part.kind {
            b"meta" => is_image(media, part)?,
            b"moov" => has_video(media, part)?,
            _ => false,
        };
    }
    let has =
        |kinds: &[[u8; 4]]| boxes.iter().any(|part| kinds.contains(&part.kind));
    let has_data = has(&[*b"mdat", *b"imda"]);
    // Such as audio, whose boxes could all be read, or at least those that say
    // what it has
    if !is_visual && (has(&[*b"moov"]) || at == media.len && !has_data) {
        return Ok(());
    }
    // Any other file may be a video whose metadata can't be found
    if !is_visual || !has_data && !has(&[*b"meta"]) {
        return Err(invalid("A box is missing or doesn't fit"));
    }
    // Some cameras add something that isn't a box
    media.zero(at..media.len)?;
    for part in &boxes {
        match &part.kind {
            b"mdat" => zero_dashcam_positions(media, part.body.clone())?,
            b"ftyp" | b"styp" | b"imda" | b"moof" | b"mfra" | b"sidx"
            | b"ssix" | b"pdin" => {}
            b"moov" => clean_movie(media, part)?,
            b"meta" if is_image(media, part)? => clean_items(media, part)?,
            // Such as the video that some phones add to photos. Some cameras
            // use free space for where they were.
            _ => erase(media, part)?,
        }
    }
    Ok(())
}

fn read_boxes(
    media: &mut Media,
    range: Range<u64>,
) -> io::Result<Vec<MediaBox>> {
    let mut boxes = Vec::new();
    let mut at = range.start;
    // Some boxes have padding after those in them
    while at + 8 <= range.end {
        let part = read_box(media, at..range.end)?
            .ok_or_else(|| invalid("A box doesn't fit"))?;
        at = part.body.end;
        push_box(&mut boxes, part)?;
    }
    Ok(boxes)
}

fn push_box(boxes: &mut Vec<MediaBox>, part: MediaBox) -> io::Result<()> {
    if boxes.len() == MAX_BOXES {
        return Err(invalid("There are too many boxes"));
    }
    boxes.push(part);
    Ok(())
}

/// The box that a range starts with, or none if one doesn't fit in it.
fn read_box(
    media: &mut Media,
    range: Range<u64>,
) -> io::Result<Option<MediaBox>> {
    let start = range.start;
    let mut body = start + 8;
    if body > range.end {
        return Ok(None);
    }
    let mut end = match u32::from_be_bytes(media.array(start)?) {
        0 => range.end,
        1 if body + 8 > range.end => return Ok(None),
        1 => {
            body += 8;
            start.saturating_add(u64::from_be_bytes(media.array(start + 8)?))
        }
        size => start + u64::from(size),
    };
    let kind = media.array(start + 4)?;
    // A video that ends early can still be shown
    if &kind == b"mdat" {
        end = end.min(range.end);
    }
    let fits = body <= end && end <= range.end;
    Ok(fits.then_some(MediaBox {
        start,
        kind,
        body: body..end,
    }))
}

fn find_box<'a>(
    boxes: &'a [MediaBox],
    kinds: &[&[u8; 4]],
) -> io::Result<&'a MediaBox> {
    boxes
        .iter()
        .find(|part| kinds.contains(&&part.kind))
        .ok_or_else(|| invalid("A box is missing"))
}

/// Turn a box into free space.
fn erase(media: &mut Media, part: &MediaBox) -> io::Result<()> {
    media.write(part.start + 4, b"free")?;
    media.zero(part.body.clone())
}

/// Big-endian integers, one after another.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    /// Read an integer of up to 8 bytes, which is 0 if it has none.
    fn uint(&mut self, size: usize) -> io::Result<u64> {
        let value = self.skip(size)?;
        Ok(value
            .iter()
            .fold(0, |sum, byte| sum << 8 | u64::from(*byte)))
    }

    fn skip(&mut self, size: usize) -> io::Result<&[u8]> {
        let (skipped, rest) = self
            .0
            .split_at_checked(size)
            .ok_or_else(|| invalid("A box is too short"))?;
        self.0 = rest;
        Ok(skipped)
    }
}

fn has_video(media: &mut Media, movie: &MediaBox) -> io::Result<bool> {
    let mut has_track = false;
    for track in read_boxes(media, movie.body.clone())? {
        // Compressed tracks, which only very old videos have
        has_track |= &track.kind == b"cmov";
        if &track.kind == b"trak" {
            has_track = true;
            let (.., kind) = read_track(media, &track)?;
            if matches!(&kind, b"vide" | b"pict") {
                return Ok(true);
            }
        }
    }
    // It may be a video that wasn't finished
    if !has_track {
        return Err(invalid("A movie has no tracks"));
    }
    Ok(false)
}

/// The boxes of a track, those of its media, and what it has, such as `vide`
/// for video.
fn read_track(
    media: &mut Media,
    track: &MediaBox,
) -> io::Result<(Vec<MediaBox>, Vec<MediaBox>, [u8; 4])> {
    let boxes = read_boxes(media, track.body.clone())?;
    let track_media = find_box(&boxes, &[b"mdia"])?.body.clone();
    let media_boxes = read_boxes(media, track_media)?;
    let kind_at = find_box(&media_boxes, &[b"hdlr"])?.body.start + 8;
    Ok((boxes, media_boxes, media.array(kind_at)?))
}

fn clean_movie(media: &mut Media, movie: &MediaBox) -> io::Result<()> {
    for part in read_boxes(media, movie.body.clone())? {
        match &part.kind {
            b"mvhd" => clear_times(media, &part)?,
            b"trak" => clean_track(media, &part)?,
            b"iods" | b"mvex" => {}
            _ => erase(media, &part)?,
        }
    }
    Ok(())
}

/// Overwrite the blocks that some dashcams put between the video data.
fn zero_dashcam_positions(
    media: &mut Media,
    data: Range<u64>,
) -> io::Result<()> {
    let mut at = data.start;
    while at + 12 <= data.end {
        let end = data.end.min(at + BUFFER_SIZE);
        let part = media.read(at..end)?;
        // Each starts with its size
        let found = part.windows(12).position(|b| b.ends_with(b"freeGPS "));
        let Some(found) = found else {
            at = end - 11;
            continue;
        };
        let size = Fields(&part[found..]).uint(4)?.max(12);
        let start = at + found as u64;
        at = data.end.min(start + size);
        media.zero(start..at)?;
    }
    Ok(())
}

fn clean_track(media: &mut Media, track: &MediaBox) -> io::Result<()> {
    let (boxes, media_boxes, kind) = read_track(media, track)?;
    match &kind {
        b"vide" | b"auxv" | b"pict" | b"soun" | b"clcp" | b"subp" => {}
        // When the video starts. Others refer to the track.
        b"tmcd" => zero_samples(media, &media_boxes)?,
        // Data recorded along with the video, which for some cameras includes
        // where they were all the time. Others write that as subtitles, in too
        // many ways to tell them apart.
        _ => {
            zero_samples(media, &media_boxes)?;
            return erase(media, track);
        }
    }
    for part in &boxes {
        match &part.kind {
            b"tkhd" => clear_times(media, part)?,
            b"mdia" | b"edts" | b"tref" | b"trgr" | b"tapt" | b"clip"
            | b"matt" | b"load" | b"imap" | b"txas" => {}
            b"uuid" if is_spherical(media, part)? => {}
            _ => erase(media, part)?,
        }
    }
    for part in &media_boxes {
        match &part.kind {
            b"mdhd" => clear_times(media, part)?,
            b"hdlr" | b"minf" | b"elng" => {}
            _ => erase(media, part)?,
        }
    }
    Ok(())
}

/// Whether a `uuid` box tells how to show a 360° video.
fn is_spherical(media: &mut Media, part: &MediaBox) -> io::Result<bool> {
    let id = 0xffcc8263_f8554a93_8814587a_02521fdd_u128.to_be_bytes();
    let start = part.body.start;
    Ok(start + 16 <= part.body.end && media.array(start)? == id)
}

/// Clear when something was created and modified.
fn clear_times(media: &mut Media, header: &MediaBox) -> io::Result<()> {
    let start = header.body.start;
    let [version] = media.array(start)?;
    let size = if version == 0 { 8 } else { 16 };
    media.zero(start + 4..start + 4 + size)
}

/// Overwrite the data of a track, which consists of chunks of samples.
fn zero_samples(media: &mut Media, track_media: &[MediaBox]) -> io::Result<()> {
    let info = find_box(track_media, &[b"minf"])?.body.clone();
    let info = read_boxes(media, info)?;
    let table = find_box(&info, &[b"stbl"])?.body.clone();
    let table = read_boxes(media, table)?;

    let sizes = media.read(find_box(&table, &[b"stsz"])?.body.clone())?;
    let mut sizes = Fields(&sizes);
    sizes.uint(4)?;
    // Unless this is 0, all have the same size, and it isn't followed by any
    let same_size = sizes.uint(4)?;
    let mut samples_left = sizes.uint(4)?;

    // From which chunk on each has how many samples
    let runs = media.read(find_box(&table, &[b"stsc"])?.body.clone())?;
    let mut runs = Fields(&runs);
    runs.uint(4)?;
    let mut runs_left = runs.uint(4)?;
    let mut next_run = None;
    let mut samples_per_chunk = 0;

    let chunks = find_box(&table, &[b"stco", b"co64"])?;
    let position_size = if &chunks.kind == b"stco" { 4 } else { 8 };
    let chunks = media.read(chunks.body.clone())?;
    let mut chunks = Fields(&chunks);
    chunks.uint(4)?;
    for chunk in 1..=chunks.uint(4)? {
        if next_run.is_none() && runs_left > 0 {
            next_run = Some((runs.uint(4)?, runs.uint(4)?));
            runs.uint(4)?;
            runs_left -= 1;
        }
        if let Some((_, samples)) = next_run.filter(|run| run.0 <= chunk) {
            samples_per_chunk = samples;
            next_run = None;
        }
        let start = chunks.uint(position_size)?;
        let samples = samples_per_chunk.min(samples_left);
        samples_left -= samples;
        let mut size = 0;
        if same_size > 0 {
            size = samples.saturating_mul(same_size);
        } else {
            for _ in 0..samples {
                size += sizes.uint(4)?;
            }
        }
        media.zero(start..start.saturating_add(size))?;
    }
    if samples_left > 0 {
        return Err(invalid("Samples of a track can't be found"));
    }
    Ok(())
}

/// Whether a `meta` box has the items that an image consists of.
fn is_image(media: &mut Media, meta: &MediaBox) -> io::Result<bool> {
    // Its first box has to be the one that tells
    let start = meta.body.start + 8;
    if start + 16 > meta.body.end {
        return Ok(false);
    }
    let handler = media.read(start..start + 16)?;
    Ok(handler.starts_with(b"hdlr") && handler.ends_with(b"pict"))
}

/// Overwrite the items of an image that have its metadata.
fn clean_items(media: &mut Media, meta: &MediaBox) -> io::Result<()> {
    let boxes = read_boxes(media, meta.body.start + 4..meta.body.end)?;
    // Whether each is Exif data, or else XMP data, and whether it was found
    let mut metadata_items = HashMap::new();
    let infos = find_box(&boxes, &[b"iinf"])?.body.clone();
    let [version] = media.array(infos.start)?;
    let header_size = if version == 0 { 6 } else { 8 };
    for info in read_boxes(media, infos.start + header_size..infos.end)? {
        let info = media.read(info.body)?;
        let mut info = Fields(&info);
        let id_size = match info.uint(1)? {
            2 => 2,
            3 => 4,
            // Older ones have no kind
            _ => continue,
        };
        info.uint(3)?;
        let id = info.uint(id_size)?;
        info.uint(2)?;
        let is_exif = info.0.starts_with(b"Exif");
        if is_exif || info.0.starts_with(b"mime") {
            metadata_items.insert(id, (is_exif, false));
        }
    }
    if metadata_items.is_empty() {
        return Ok(());
    }

    // Some items are in the `meta` box itself
    let inner_data = find_box(&boxes, &[b"idat"]).map(|part| part.body.start);
    let locations = media.read(find_box(&boxes, &[b"iloc"])?.body.clone())?;
    let mut locations = Fields(&locations);
    let version = locations.uint(1)?;
    locations.uint(3)?;
    let sizes = locations.uint(2)? as usize;
    let field_size = |shift: usize| sizes >> shift & 0xF;
    let (start_size, length_size) = (field_size(12), field_size(8));
    let base_size = field_size(4);
    let index_size = if version == 0 { 0 } else { field_size(0) };
    let count_size = if version < 2 { 2 } else { 4 };
    let part_size = index_size + start_size + length_size;
    for _ in 0..locations.uint(count_size)? {
        let id = locations.uint(count_size)?;
        let method = if version == 0 {
            0
        } else {
            locations.uint(2)? & 0xF
        };
        locations.uint(2)?;
        let base = locations.uint(base_size)?;
        let parts = locations.uint(2)?;
        let Some((is_exif, is_found)) = metadata_items.get_mut(&id) else {
            locations.skip(parts as usize * part_size)?;
            continue;
        };
        *is_found |= parts > 0;
        for part in 0..parts {
            locations.uint(index_size)?;
            let start = locations.uint(start_size)?;
            let length = locations.uint(length_size)?;
            // Without a length, it is all of the file
            if length == 0 {
                return Err(invalid("Metadata can't be found"));
            }
            let base = match (method, &inner_data) {
                (0, _) => base,
                (1, Ok(inner_data)) => inner_data.saturating_add(base),
                _ => return Err(invalid("Metadata can't be found")),
            };
            let start = base.saturating_add(start);
            let range = start..start.saturating_add(length);
            if *is_exif && part == 0 {
                // After where it starts. The orientation is stored elsewhere.
                let mut exif = vec![0; 4];
                exif.extend(oriented_exif(1));
                media.overwrite(range, &exif)?;
            } else {
                media.zero(range)?;
            }
        }
    }
    if metadata_items.values().any(|(_, is_found)| !is_found) {
        return Err(invalid("Metadata can't be found"));
    }
    Ok(())
}
