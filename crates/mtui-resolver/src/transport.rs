//! Takes the sound out of a segment that also holds the picture.
//!
//! Such a segment is an MPEG transport stream: packets of 188 bytes, each
//! belonging to one numbered part. A first table names the second, which says
//! what the parts are.

const PACKET: usize = 188;
const AAC: u8 = 0x0f;

pub(crate) fn is_transport(segment: &[u8]) -> bool {
    segment.first() == Some(&0x47) && segment.len().is_multiple_of(PACKET) && segment.get(PACKET).is_none_or(|next| *next == 0x47)
}

/// The bare AAC frames in `segment`, or `None` when there are none.
#[allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
pub(crate) fn audio(segment: &[u8]) -> Option<Vec<u8>> {
    let (mut table, mut sound) = (None, None);
    let mut frames = Vec::new();
    for packet in segment.chunks_exact(PACKET) {
        let part = number(packet, 1)?;
        let starts = packet[1] & 0x40 != 0;
        if packet[3] & 0x10 == 0 {
            continue;
        }
        let skip = if packet[3] & 0x20 == 0 { 4 } else { 5 + usize::from(packet[4]) };
        let Some(content) = packet.get(skip..) else { continue };
        if starts && part == 0 {
            table = number(section(content)?, 10);
        } else if starts && Some(part) == table {
            sound = find_sound(section(content)?);
        } else if Some(part) == sound {
            // A run of frames begins with a header of its own.
            let header = if starts { 9 + usize::from(*content.get(8)?) } else { 0 };
            frames.extend_from_slice(content.get(header..)?);
        }
    }
    (!frames.is_empty()).then_some(frames)
}

/// The 13-bit part number at `at`.
fn number(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from(bytes.get(at)? & 0x1f) << 8 | u16::from(*bytes.get(at + 1)?))
}

fn section(content: &[u8]) -> Option<&[u8]> {
    content.get(1 + usize::from(*content.first()?)..)
}

fn find_sound(table: &[u8]) -> Option<u16> {
    let length = |at: usize| Some(usize::from(table.get(at)? & 0x0f) << 8 | usize::from(*table.get(at + 1)?));
    // What follows the parts is a checksum of four bytes.
    let end = (3 + length(1)?).checked_sub(4)?;
    let mut at = 12 + length(10)?;
    while at < end {
        if table.get(at) == Some(&AAC) {
            return number(table, at + 1);
        }
        at += 5 + length(at + 3)?;
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn packet(part: u16, starts: bool, content: &[u8]) -> Vec<u8> {
        let mut packet = vec![0x47, (part >> 8) as u8 | if starts { 0x40 } else { 0 }, part as u8];
        let spare = PACKET - 4 - content.len();
        packet.push(if spare == 0 { 0x10 } else { 0x30 });
        if spare > 0 {
            packet.push(spare as u8 - 1);
            packet.resize(4 + spare, 0xff);
        }
        packet.extend(content);
        assert_eq!(packet.len(), PACKET);
        packet
    }

    /// `frames` beside a picture, the way YouTube sends them.
    pub(crate) fn mixed(frames: &[u8]) -> Vec<u8> {
        let mut out = packet(0, true, &[0, 0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0, 0, 0, 0, 0]);
        out.extend(packet(0x1000, true, &[
            0, 2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 0, 0xf0, 0,
            0x1b, 0xe1, 0, 0xf0, 0, 0x0f, 0xe1, 1, 0xf0, 0, 0, 0, 0, 0,
        ]));
        out.extend(packet(0x100, true, &[0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 1, 2, 3]));
        let mut run = vec![0, 0, 1, 0xc0, 0, 0, 0x80, 0x80, 5, 1, 2, 3, 4, 5];
        run.extend(frames);
        for (index, content) in run.chunks(PACKET - 4).enumerate() {
            out.extend(packet(0x101, index == 0, content));
            out.extend(packet(0x100, false, &[9; 100]));
        }
        out
    }

    #[test]
    fn only_the_sound_is_kept() {
        let frames: Vec<u8> = (0..1000).map(|index| index as u8).collect();
        let segment = mixed(&frames);
        assert!(is_transport(&segment));
        assert_eq!(audio(&segment), Some(frames));
    }

    #[test]
    fn a_broken_segment_is_refused() {
        assert_eq!(audio(&packet(0x100, true, &[1; 184])), None, "no table");
        assert_eq!(audio(&packet(0, true, &[200; 184])), None, "a table beyond its packet");
        assert!(!is_transport(b"\xff\xf1bare frames"));
        assert!(!is_transport(&[0x47; PACKET - 1]));
    }
}
