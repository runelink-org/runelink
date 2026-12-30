use std::io::Read;

use uuid::Uuid;

use super::*;

fn cleaned(contents: &[u8]) -> io::Result<Vec<u8>> {
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(contents)?;
    let result = remove(&file);
    let mut contents = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut contents)?;
    std::fs::remove_file(path)?;
    result.map(|()| contents)
}

fn contains(contents: &[u8], part: &[u8]) -> bool {
    contents.windows(part.len()).any(|window| window == part)
}

/// Exif data of a rotated image with a secret, like cameras write it.
fn exif() -> Vec<u8> {
    let mut exif = b"II\x2A\0\x08\0\0\0\
        \x02\0\
        \x0F\x01\x02\0\x06\0\0\0\x26\0\0\0\
        \x12\x01\x03\0\x01\0\0\0\x06\0\0\0\
        \0\0\0\0"
        .to_vec();
    exif.extend(b"SECRET");
    exif
}

fn jpeg_segment(code: u8, content: &[u8]) -> Vec<u8> {
    let size = (content.len() as u16 + 2).to_be_bytes();
    [&[0xFF, code], &size[..], content].concat()
}

#[test]
fn jpegs_keep_how_they_look() {
    let colors = jpeg_segment(0xE2, b"ICC_PROFILE\0colors");
    // With an escaped 0xFF, a restart marker, and a second scan
    let scans = b"\xFF\xDA\0\x02\x01\xFF\0\x02\xFF\xD0\x03\xFF\xDA\0\x02\x04";
    let image = [
        b"\xFF\xD8",
        &*jpeg_segment(0xE1, &[b"Exif\0\0", &*exif()].concat()),
        &colors,
        &jpeg_segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0SECRET"),
        &jpeg_segment(0xFE, b"SECRET"),
        scans,
        b"\xFF\xD9",
    ]
    .concat();
    // Such as a brightness map, and then a video
    let file = [&*image, &image, b"\0\0\0\x18ftypSECRET\xFF\xD8\xFF"].concat();

    let cleaned = cleaned(&file).unwrap();
    assert_eq!(cleaned.len(), file.len());
    assert!(!contains(&cleaned, b"SECRET"));
    for image in cleaned.chunks(image.len()).take(2) {
        assert_eq!(exif_orientation(&image[6..]), Some(6));
        assert!(contains(image, &colors));
        assert!(contains(image, scans));
    }
    assert!(cleaned[image.len() * 2..].iter().all(|byte| *byte == 0));
}

#[test]
fn pngs_stay_valid() {
    fn chunk(kind: &[u8; 4], content: &[u8], checksum: u32) -> Vec<u8> {
        let size = (content.len() as u32).to_be_bytes();
        [&size, &kind[..], content, &checksum.to_be_bytes()].concat()
    }
    let signature = b"\x89PNG\r\n\x1A\n";
    let gamma = chunk(b"gAMA", &[0, 0, 0xB1, 0x8F], 0x0BFC_6105);
    // The checksum is defined by the format, and the same in every PNG
    let end = chunk(b"IEND", b"", 0xAE42_6082);
    let file = [
        signature,
        &*gamma,
        &chunk(b"tEXt", b"SECRET", 0),
        &chunk(b"eXIf", &exif(), 0),
        &end,
        b"SECRET",
    ]
    .concat();

    let mut new_exif = oriented_exif(6).to_vec();
    new_exif.resize(exif().len(), 0);
    assert_eq!(images::png_checksum(b"IEND".iter().copied()), 0xAE42_6082);
    let checksum = |kind: &[u8; 4], content: &[u8]| {
        images::png_checksum(kind.iter().chain(content).copied())
    };
    let expected = [
        signature,
        &*gamma,
        &chunk(b"nuLl", &[0; 6], checksum(b"nuLl", &[0; 6])),
        &chunk(b"eXIf", &new_exif, checksum(b"eXIf", &new_exif)),
        &end,
        &[0; 6],
    ]
    .concat();
    assert_eq!(cleaned(&file).unwrap(), expected);
}

#[test]
fn gifs_stay_valid() {
    let gif = |others: [&[u8]; 2]| {
        [
            // With a color table, like the frame
            &b"GIF89a\x01\0\x01\0\x80\0\0colors"[..],
            b"!\xFF\x0BNETSCAPE2.0\x03\x01\0\0\0",
            others[0],
            b"!\xF9\x04time\0",
            b",\0\0\0\0\x01\0\x01\0\x80colors\x02\x05image\0",
            others[1],
            b";",
        ]
        .concat()
    };
    // The sizes that follow XMP data are read from it, up to the end of them
    let sizes = (0..=255).rev().collect::<Vec<u8>>();
    let xmp = [b"!\xFF\x0BXMP DataXMP<SECRET>\x01", &*sizes, b"\0"].concat();
    let comment = b"!\xFE\x06SECRET\x06SECRET\0";

    // Of the XMP data, 277 bytes are left for blocks
    let empty_xmp = [
        &b"!\xFE\xFF"[..],
        &[0; 255],
        &[20],
        &[0; 20],
        // Ends them
        &[0],
    ]
    .concat();
    let empty_comment = [&b"!\xFE\x0D"[..], &[0; 13], &[0]].concat();
    let file = [&*gif([&xmp, comment]), b"SECRET"].concat();
    let expected = [&*gif([&empty_xmp, &empty_comment]), &[0; 6]].concat();
    assert_eq!(cleaned(&file).unwrap(), expected);

    // Its blocks can't be as large as possible, or a byte would be left
    let comment =
        |byte: u8| [&b"!\xFE\xFE"[..], &[byte; 254], &[1, byte, 0]].concat();
    assert_eq!(
        cleaned(&gif([&comment(b'S'), b""])).unwrap(),
        gif([&comment(0), b""])
    );

    // Those that end early can still be shown
    for len in 0..file.len() {
        assert_eq!(cleaned(&file[..len]).unwrap().len(), len);
    }
}

#[test]
fn webps_stay_valid() {
    fn chunk(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u32).to_le_bytes();
        let padding = &[0][..content.len() % 2];
        [kind, &size[..], content, padding].concat()
    }
    let webp = |flags: u8, exif: &[u8], other: &[u8]| {
        let chunks = [
            chunk(b"VP8X", &[flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            chunk(b"VP8 ", b"image"),
            chunk(b"EXIF", exif),
            other.to_vec(),
        ]
        .concat();
        let size = (chunks.len() as u32 + 4).to_le_bytes();
        [b"RIFF", &size[..], b"WEBP", &chunks].concat()
    };
    let mut new_exif = oriented_exif(6).to_vec();
    new_exif.resize(exif().len(), 0);
    assert_eq!(
        cleaned(&webp(0x0C, &exif(), &chunk(b"XMP ", b"SECRET"))).unwrap(),
        webp(0x08, &new_exif, &chunk(b"JUNK", &[0; 6])),
    );
}

fn media_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let size = (content.len() as u32 + 8).to_be_bytes();
    [&size, &kind[..], content].concat()
}

/// A box with a version and flags, which are 0.
fn full_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    media_box(kind, &[&[0; 4], content].concat())
}

fn handler(kind: &[u8; 4]) -> Vec<u8> {
    full_box(b"hdlr", &[&[0; 4], &kind[..], &[0; 13]].concat())
}

/// An image, Exif data, and XMP data, which are items 1 to 3.
fn heif(locations: &[u8], data: &[u8]) -> Vec<u8> {
    let info = |id: u8, kind: &[u8; 4]| {
        let content = [&[2, 0, 0, 0, 0, id, 0, 0], &kind[..], &[0]].concat();
        media_box(b"infe", &content)
    };
    let infos = [info(1, b"hvc1"), info(2, b"Exif"), info(3, b"mime")];
    let infos = [&[0, 3], &*infos.concat()].concat();
    let items = [
        handler(b"pict"),
        full_box(b"iinf", &infos),
        locations.to_vec(),
    ];
    [
        media_box(b"ftyp", b"heic\0\0\0\0"),
        full_box(b"meta", &items.concat()),
        media_box(b"mdat", data),
    ]
    .concat()
}

#[test]
fn heif_images_lose_their_metadata_items() {
    let file = |data_at: u32, data: &[u8]| {
        // Each has one part, with a position and length of 4 bytes
        let mut locations = vec![0x44, 0, 0, 3];
        for (id, start, size) in [(1, 0, 5), (2, 5, 40), (3, 45, 6)] {
            locations.extend([0, id, 0, 0, 0, 1]);
            locations.extend((data_at + start).to_be_bytes());
            locations.extend(u32::to_be_bytes(size));
        }
        heif(&full_box(b"iloc", &locations), data)
    };
    let data = [&b"image"[..], &[b'S'; 40], b"SECRET"].concat();
    let data_at = (file(0, &data).len() - data.len()) as u32;

    let mut exif = [&[0; 4][..], &oriented_exif(1)].concat();
    exif.resize(40, 0);
    let expected = [&b"image"[..], &exif, &[0; 6]].concat();
    assert_eq!(
        cleaned(&file(data_at, &data)).unwrap(),
        file(data_at, &expected)
    );
}

/// A movie with a second track, which has two samples in one chunk.
fn movie(kinds: [&[u8; 4]; 2], samples: &[u8; 8], other: &[u8]) -> Vec<u8> {
    let table = |chunk_at: u32| {
        [
            full_box(b"stsz", b"\0\0\0\0\0\0\0\x02\0\0\0\x03\0\0\0\x05"),
            full_box(b"stsc", b"\0\0\0\x01\0\0\0\x01\0\0\0\x02\0\0\0\x01"),
            full_box(
                b"stco",
                &[&[0, 0, 0, 1], &chunk_at.to_be_bytes()[..]].concat(),
            ),
        ]
        .concat()
    };
    let track = |kind: &[u8; 4], table: &[u8]| {
        let info = media_box(b"minf", &media_box(b"stbl", table));
        let track_media = [handler(kind), info].concat();
        media_box(b"trak", &media_box(b"mdia", &track_media))
    };
    let start = [
        media_box(b"ftyp", b"isom\0\0\0\0"),
        media_box(b"mdat", &[b"frames ", &samples[..]].concat()),
    ]
    .concat();
    let samples_at = start.len() as u32 - 8;
    let content = [
        full_box(b"mvhd", b"TIMETIMEkept"),
        track(kinds[0], b""),
        track(kinds[1], &table(samples_at)),
        other.to_vec(),
    ];
    [start, media_box(b"moov", &content.concat())].concat()
}

#[test]
fn videos_lose_their_location() {
    let location = media_box(b"udta", &media_box(b"\xA9xyz", b"SECRET"));
    let movie = movie([b"vide", b"meta"], b"POSITION", &location);
    let file = [
        media_box(b"free", b"GPS SECRET"),
        movie,
        b"\0\0\xFF\xFFSECRET, which isn't a box".to_vec(),
    ]
    .concat();
    let cleaned = cleaned(&file).unwrap();
    assert_eq!(cleaned.len(), file.len());
    for removed in [&b"SECRET"[..], b"TIME", b"stco"] {
        assert!(!contains(&cleaned, removed));
    }
    for kept in [&b"frames "[..], b"vide", b"kept"] {
        assert!(contains(&cleaned, kept));
    }
}

#[test]
fn only_known_tracks_stay() {
    for (kind, samples, is_kept) in [
        (b"soun", b"\0sound \0", true),
        (b"sbtl", b"\0\x06GPS(12", false),
        (b"camm", b"POSITION", false),
    ] {
        let file = movie([b"vide", kind], samples, b"");
        let cleaned = cleaned(&file).unwrap();
        assert_eq!(contains(&cleaned, samples), is_kept);
        assert_eq!(contains(&cleaned, kind), is_kept);
    }
}

#[test]
fn dashcam_videos_lose_their_positions() {
    let block = [&[0, 0, 0, 18][..], b"freeGPS SECRET"].concat();
    let data = [b"frame ", &*block, b" frame ", &block, b" frame"].concat();
    let movie = movie([b"vide", b"soun"], b"\0sound \0", b"");
    let file = [media_box(b"mdat", &data), movie].concat();
    let cleaned = cleaned(&file).unwrap();
    let gap = [0; 18];
    let expected = [b"frame ", &gap[..], b" frame ", &gap, b" frame"].concat();
    assert_eq!(cleaned[8..][..data.len()], expected);
}

#[test]
fn other_files_stay_the_same() {
    let title = media_box(b"udta", &media_box(b"\xA9nam", b"title"));
    for file in [
        &b""[..],
        b"\xFF\xD8",
        b"The wide road",
        b"GIFs are images",
        &movie([b"soun", b"text"], b"\0\x06title!", &title),
        &media_box(b"moov", &media_box(b"cmov", b"compressed")),
    ] {
        assert_eq!(cleaned(file).unwrap(), file);
    }
}

#[test]
fn damaged_files_are_refused() {
    // Its movie ends after the file
    let video = b"\0\0\0\x08ftyp\0\0\0\xFFmoovSECRET";
    // The size of its Exif item isn't given
    let locations = b"\x40\0\0\x01\0\x02\0\0\0\x01\0\0\0\0";
    let image = heif(&full_box(b"iloc", locations), b"SECRET");
    // No item says where it is
    let lost_image = heif(&full_box(b"iloc", &[0x44, 0, 0, 0]), b"SECRET");
    // A track has a sample that isn't in any chunk
    let mut lost_sample = movie([b"vide", b"camm"], b"POSITION", b"");
    let sizes_at = lost_sample.windows(4).position(|part| part == b"stsz");
    lost_sample[sizes_at.unwrap() + 15] += 1;
    // Its samples are said to be after the end of the file
    let mut far_samples = movie([b"vide", b"camm"], b"POSITION", b"");
    let chunks_at = far_samples.windows(4).position(|part| part == b"stco");
    far_samples[chunks_at.unwrap() + 12] = 1;
    // The movie's data comes after something that isn't a box
    let movie = movie([b"vide", b"soun"], b"\0sound \0", b"");
    let data_end = 16 + 23;
    let moved = [&movie[data_end..], &[0; 16], &movie[..data_end]].concat();
    for file in [
        &video[..],
        &image,
        &lost_image,
        &lost_sample,
        &far_samples,
        &moved,
        // It ends before the part that tells what is where
        &movie[..data_end],
        &[&movie[..data_end], &media_box(b"moov", b"")].concat(),
    ] {
        let kind = cleaned(file).unwrap_err().kind();
        assert_eq!(kind, io::ErrorKind::InvalidData);
    }
}
