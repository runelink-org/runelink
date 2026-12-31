//! Opus packets, with or without redundant audio (RED, RFC 2198), in which
//! each packet repeats the ones before it. That is what sounds best when
//! packets are lost, and browsers support it but don't prefer it.

use std::{borrow::Cow, time::Instant};

/// How many RTP time units Opus has in a millisecond, whatever it encodes
const TIME_PER_MS: i64 = 48;

/// How far a sender's numbers may jump, which is more than get lost in a
/// connection that lives. Receivers lose track of numbers after larger jumps.
const MAX_JUMP: i64 = 1000;

/// Where the block headers of a redundant audio packet end, and where its
/// newest audio starts.
fn red_layout(payload: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0;
    let mut redundant = 0;
    // Each older block has a header of 4 bytes, which ends with its length
    while payload.get(at)? & 0x80 != 0 {
        let length = [*payload.get(at + 2)?, *payload.get(at + 3)?];
        redundant += usize::from(u16::from_be_bytes(length) & 0x3ff);
        at += 4;
    }
    let audio = at + 1 + redundant;
    (audio < payload.len()).then_some((at + 1, audio))
}

/// Turns the payload of an audio packet into one for a receiver, who names
/// Opus `opus` and may not support redundant audio. None if it is malformed.
pub fn payload_for(
    payload: &[u8],
    is_red: bool,
    supports_red: bool,
    opus: u8,
) -> Option<Cow<'_, [u8]>> {
    if !is_red {
        return Some(payload.into());
    }
    let (headers_end, audio) = red_layout(payload)?;
    if !supports_red {
        return Some(payload[audio..].into());
    }
    let mut payload = payload.to_vec();
    for header in payload[..headers_end].chunks_mut(4) {
        header[0] = header[0] & 0x80 | opus;
    }
    Some(payload.into())
}

/// Numbers the packets that a receiver gets in one media section, whose
/// senders each have unrelated numbers.
#[derive(Default)]
pub struct Numbering {
    /// The media connection and the stream in it that the packets come from
    source: Option<(u64, u32)>,
    /// The first number taken from the source
    first: i64,
    offset: i64,
    time_offset: i64,
    /// The newest number and time that went out, and when
    newest: Option<(i64, i64, Instant)>,
}

impl Numbering {
    /// The number and time to send a packet with, or none for one from before
    /// the first. Lost packets stay missing, so the receiver notices.
    pub fn next(
        &mut self,
        source: (u64, u32),
        number: i64,
        time: i64,
        now: Instant,
    ) -> Option<(u64, u32)> {
        let goes_on = self.source == Some(source)
            && self.newest.is_some_and(|(newest, ..)| {
                (number + self.offset - newest).abs() <= MAX_JUMP
            });
        if !goes_on {
            let (last_number, last_time) =
                self.newest.map_or((0, 0), |(number, time, at)| {
                    let passed = now.saturating_duration_since(at).as_millis();
                    (number, time + passed.max(1) as i64 * TIME_PER_MS)
                });
            self.source = Some(source);
            self.first = number;
            self.offset = last_number + 1 - number;
            self.time_offset = last_time - time;
        }
        if number < self.first {
            return None;
        }
        let number = number + self.offset;
        let time = time + self.time_offset;
        if self.newest.is_none_or(|(newest, ..)| number > newest) {
            self.newest = Some((number, time, now));
        }
        Some((number as u64, time as u32))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Two older blocks of 2 and 1 bytes, and then the newest audio
    const RED: [u8; 14] = red(111);

    const fn red(opus: u8) -> [u8; 14] {
        let older = 0x80 | opus;
        [older, 15, 0, 2, older, 7, 0x80, 1, opus, 1, 2, 3, 4, 5]
    }

    #[test]
    fn red_becomes_what_the_receiver_supports() {
        let plain = payload_for(&RED, true, false, 109).unwrap();
        assert_eq!(*plain, [4, 5]);
        assert_eq!(*payload_for(&RED, true, true, 109).unwrap(), red(109));
        assert_eq!(*payload_for(&[4, 5], false, true, 109).unwrap(), [4, 5]);
    }

    #[test]
    fn malformed_red_is_dropped() {
        for length in 0..=12 {
            assert!(payload_for(&RED[..length], true, false, 111).is_none());
            assert!(payload_for(&RED[..length], true, true, 111).is_none());
        }
    }

    #[test]
    fn numbers_go_on_whoever_sends() {
        let now = Instant::now();
        let mut numbering = Numbering::default();
        let (alice, bob) = ((1, 7), (2, 7));
        assert_eq!(numbering.next(alice, 5000, 70_000, now), Some((1, 0)));
        assert_eq!(numbering.next(alice, 5002, 71_920, now), Some((3, 1920)));
        assert_eq!(numbering.next(alice, 5001, 70_960, now), Some((2, 960)));
        assert_eq!(numbering.next(alice, 4999, 69_040, now), None);
        let later = now + Duration::from_secs(1);
        assert_eq!(numbering.next(bob, 9, 500, later), Some((4, 49_920)));
        assert_eq!(numbering.next(bob, 10, 1460, later), Some((5, 50_880)));
        // The same connection with another stream, and then a jump in it
        assert_eq!(numbering.next((2, 8), 3, 0, later), Some((6, 50_928)));
        assert_eq!(numbering.next((2, 8), 30_000, 0, later), Some((7, 50_976)));
    }
}
