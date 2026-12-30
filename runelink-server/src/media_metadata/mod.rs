//! Removes metadata from photos and videos, such as where and when they were
//! taken. What affects how they look stays, such as their orientation.
//!
//! This overwrites the metadata in place, since these formats refer to their
//! contents by position. The image and video data isn't touched.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
};

mod images;
mod isobmff;

/// Remove the metadata of a file if it is a JPEG, PNG, GIF, WebP, HEIF, or
/// AVIF image, or an MP4 or QuickTime video. Its contents decide that.
///
/// Fails with [`io::ErrorKind::InvalidData`] if it is damaged, so that its
/// metadata can't be found.
pub fn remove(file: &File) -> io::Result<()> {
    let mut media = Media::new(file)?;
    let start = media.read(0..media.len.min(12))?;
    match start.as_slice() {
        [0xFF, 0xD8, 0xFF, ..] => images::clean_jpeg(&mut media),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', ..] => {
            images::clean_png(&mut media)
        }
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => {
            images::clean_gif(&mut media)
        }
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => {
            images::clean_webp(&mut media)
        }
        _ if isobmff::is_start(&start, media.len) => isobmff::clean(&mut media),
        _ => Ok(()),
    }
}

fn invalid(problem: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, problem)
}

/// The most that is read at once, which is far more than any real metadata or
/// table of a video takes up.
const MAX_READ: u64 = 8 << 20;

/// How many parts can be overwritten, which is far more than real files need.
const MAX_WRITES: u32 = 1 << 19;

const BUFFER_SIZE: u64 = 1 << 16;

/// A file that is read through a buffer. What was overwritten may still be read
/// as it was before.
struct Media<'a> {
    file: &'a File,
    len: u64,
    buffer: Vec<u8>,
    buffer_at: u64,
    zeroed: u64,
    writes: u32,
}

impl<'a> Media<'a> {
    fn new(file: &'a File) -> io::Result<Self> {
        Ok(Self {
            file,
            len: file.metadata()?.len(),
            buffer: Vec::new(),
            buffer_at: 0,
            zeroed: 0,
            writes: 0,
        })
    }

    fn read(&mut self, range: Range<u64>) -> io::Result<Vec<u8>> {
        let size = range
            .end
            .checked_sub(range.start)
            .ok_or_else(|| invalid("A part ends before it starts"))?;
        if range.end > self.len {
            return Err(invalid("The file ends early"));
        }
        if size > MAX_READ {
            return Err(invalid("A part is too large"));
        }
        let is_buffered = self.buffer_at <= range.start
            && range.end <= self.buffer_at + self.buffer.len() as u64;
        if !is_buffered {
            let size = size.max(BUFFER_SIZE).min(self.len - range.start);
            self.buffer.resize(size as usize, 0);
            self.buffer_at = range.start;
            self.file.seek(SeekFrom::Start(range.start))?;
            self.file.read_exact(&mut self.buffer)?;
        }
        let start = (range.start - self.buffer_at) as usize;
        Ok(self.buffer[start..start + size as usize].to_vec())
    }

    fn array<const N: usize>(&mut self, at: u64) -> io::Result<[u8; N]> {
        let bytes = self.read(at..at.saturating_add(N as u64))?;
        Ok(bytes.try_into().expect("it reads as many bytes"))
    }

    /// The position of the first byte from `at` on that matches.
    fn find(
        &mut self,
        mut at: u64,
        matches: impl Fn(u8) -> bool,
    ) -> io::Result<Option<u64>> {
        while at < self.len {
            // Only fills the buffer if `at` isn't in it
            self.read(at..at + 1)?;
            let buffered = &self.buffer[(at - self.buffer_at) as usize..];
            if let Some(found) = buffered.iter().position(|b| matches(*b)) {
                return Ok(Some(at + found as u64));
            }
            at += buffered.len() as u64;
        }
        Ok(None)
    }

    /// Overwrite what is in the file, which may end early.
    fn write(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        self.writes += 1;
        if self.writes > MAX_WRITES {
            return Err(invalid("There are too many parts"));
        }
        if at >= self.len {
            return Ok(());
        }
        let size = (self.len - at).min(bytes.len() as u64);
        self.file.seek(SeekFrom::Start(at))?;
        self.file.write_all(&bytes[..size as usize])
    }

    fn zero(&mut self, range: Range<u64>) -> io::Result<()> {
        static ZEROS: [u8; BUFFER_SIZE as usize] = [0; BUFFER_SIZE as usize];
        let end = range.end;
        if end > self.len {
            return Err(invalid("A part isn't in the file"));
        }
        // Nothing is overwritten twice, unless a file has parts that overlap to
        // keep the host busy
        self.zeroed += end.saturating_sub(range.start);
        if self.zeroed > self.len {
            return Err(invalid("Parts overlap"));
        }
        let mut at = range.start;
        while at < end {
            let size = (end - at).min(BUFFER_SIZE);
            self.write(at, &ZEROS[..size as usize])?;
            at += size;
        }
        Ok(())
    }

    /// Overwrite a part with zeros after as much of `start` as fits in it.
    fn overwrite(&mut self, range: Range<u64>, start: &[u8]) -> io::Result<()> {
        self.zero(range.clone())?;
        let size = (range.end - range.start).min(start.len() as u64);
        self.write(range.start, &start[..size as usize])
    }

    /// The Exif data to replace that of an image with, which only has the
    /// image's orientation.
    fn cleaned_exif(&mut self, range: Range<u64>) -> io::Result<[u8; 26]> {
        let end = range.end.min(range.start + BUFFER_SIZE);
        let exif = self.read(range.start..end)?;
        Ok(oriented_exif(exif_orientation(&exif).unwrap_or(1)))
    }
}

/// Exif data with only an orientation, which is 1 for an image that is shown as
/// it is stored.
fn oriented_exif(orientation: u8) -> [u8; 26] {
    let mut exif = *b"MM\0\x2A\0\0\0\x08\
        \0\x01\
        \x01\x12\0\x03\0\0\0\x01\0\0\0\0\
        \0\0\0\0";
    exif[19] = orientation;
    exif
}

fn exif_orientation(exif: &[u8]) -> Option<u8> {
    // Some WebP and PNG images have the prefix of JPEG images
    let tiff = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let is_big_endian = tiff.starts_with(b"MM");
    if !is_big_endian && !tiff.starts_with(b"II") {
        return None;
    }
    let uint = |at: usize, size: usize| {
        let bytes = tiff.get(at..at.checked_add(size)?)?.iter();
        let add = |sum: usize, byte: &u8| sum << 8 | usize::from(*byte);
        Some(if is_big_endian {
            bytes.fold(0, add)
        } else {
            bytes.rev().fold(0, add)
        })
    };
    let directory = uint(4, 4)?;
    let entries = uint(directory, 2)?;
    (0..entries)
        .map(|entry| directory + 2 + entry * 12)
        .find(|at| uint(*at, 2) == Some(0x0112))
        .and_then(|at| uint(at + 8, 2))
        .and_then(|orientation| u8::try_from(orientation).ok())
        .filter(|orientation| (1..=8).contains(orientation))
}

#[cfg(test)]
mod tests;
