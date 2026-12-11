//! A minimal Ogg bitstream (RFC 3533) for one logical stream: [`write`] packs packets into
//! pages, [`pages`] walks them back. Enough for Ogg Opus voice messages; no multiplexing, no
//! chained streams. Pages are checked against their CRC; a broken page ends the walk.

/// Packets per page at most: about one second of 20 ms Opus packets.
const PACKETS_PER_PAGE: usize = 50;
const MAX_SEGMENTS: usize = 255;
const SEGMENT_BYTES: usize = 255;
const CAPTURE: &[u8; 4] = b"OggS";
const HEADER_BYTES: usize = 27;
const CRC_OFFSET: usize = 22;
const FLAG_CONTINUED: u8 = 0x01;
const FLAG_FIRST: u8 = 0x02;
const FLAG_LAST: u8 = 0x04;
const CRC_POLYNOMIAL: u32 = 0x04C1_1DB7;
const CRC_TABLE: [u32; 256] = crc_table();

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ CRC_POLYNOMIAL
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

/// Ogg's CRC-32: not reflected, initial value and final xor zero.
fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |crc, byte| crc_step(crc, *byte))
}

fn crc_step(crc: u32, byte: u8) -> u32 {
    (crc << 8) ^ CRC_TABLE[((crc >> 24) as u8 ^ byte) as usize]
}

/// One packet and the granule position (stream sample count) once it is decoded.
pub struct Packet<'a> {
    pub data: &'a [u8],
    pub granule: u64,
}

/// The stream as Ogg pages: each header packet on a page of its own (as Ogg Opus requires),
/// then the audio packets, the last page marked as the end of the stream. A packet must fit
/// one page (under 64 KiB); Opus packets are far smaller.
pub fn write<'a>(
    serial: u32,
    headers: &[&[u8]],
    audio: impl IntoIterator<Item = Packet<'a>>,
) -> Vec<u8> {
    let mut writer = PageWriter {
        out: Vec::new(),
        serial,
        sequence: 0,
    };
    let mut audio = audio.into_iter().peekable();
    for (index, header) in headers.iter().enumerate() {
        let first = if index == 0 { FLAG_FIRST } else { 0 };
        let last = if index + 1 == headers.len() && audio.peek().is_none() {
            FLAG_LAST
        } else {
            0
        };
        writer.page(&[header], 0, first | last);
    }
    let mut page: Vec<&[u8]> = Vec::with_capacity(PACKETS_PER_PAGE);
    let mut segments = 0;
    let mut granule = 0;
    while let Some(packet) = audio.next() {
        let needed = packet.data.len() / SEGMENT_BYTES + 1;
        if !page.is_empty() && (segments + needed > MAX_SEGMENTS || page.len() == PACKETS_PER_PAGE)
        {
            writer.page(&page, granule, 0);
            page.clear();
            segments = 0;
        }
        page.push(packet.data);
        segments += needed;
        granule = packet.granule;
        if audio.peek().is_none() {
            writer.page(&page, granule, FLAG_LAST);
        }
    }
    writer.out
}

struct PageWriter {
    out: Vec<u8>,
    serial: u32,
    sequence: u32,
}

impl PageWriter {
    fn page(&mut self, packets: &[&[u8]], granule: u64, flags: u8) {
        let start = self.out.len();
        self.out.extend_from_slice(CAPTURE);
        self.out.push(0); // version
        self.out.push(flags);
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.sequence.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]); // CRC, filled in below
        let lacing_at = self.out.len();
        self.out.push(0);
        for packet in packets {
            let full = packet.len() / SEGMENT_BYTES;
            self.out
                .extend(std::iter::repeat_n(SEGMENT_BYTES as u8, full));
            self.out.push((packet.len() % SEGMENT_BYTES) as u8);
        }
        self.out[lacing_at] = (self.out.len() - lacing_at - 1) as u8;
        for packet in packets {
            self.out.extend_from_slice(packet);
        }
        let checksum = crc(&self.out[start..]);
        self.out[start + CRC_OFFSET..start + CRC_OFFSET + 4]
            .copy_from_slice(&checksum.to_le_bytes());
        self.sequence += 1;
    }
}

/// One page as stored.
pub struct Page<'a> {
    pub granule: u64,
    pub continued: bool,
    lacing: &'a [u8],
    body: &'a [u8],
}

impl<'a> Page<'a> {
    /// The page's packet pieces, each with whether it ends its packet (a piece without an end
    /// continues on the next page).
    pub fn pieces(&self) -> impl Iterator<Item = (&'a [u8], bool)> + 'a {
        let (lacing, body) = (self.lacing, self.body);
        let mut offset = 0;
        let mut start = 0;
        lacing
            .iter()
            .enumerate()
            .filter_map(move |(index, &value)| {
                offset += usize::from(value);
                let ends = value < SEGMENT_BYTES as u8;
                if ends || index + 1 == lacing.len() {
                    let piece = &body[start..offset];
                    start = offset;
                    Some((piece, ends))
                } else {
                    None
                }
            })
    }
}

/// The pages of `bytes` in order, up to the first that is cut off or fails its CRC.
pub fn pages(bytes: &[u8]) -> impl Iterator<Item = Page<'_>> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        let (page, length) = parse_page(rest)?;
        rest = &rest[length..];
        Some(page)
    })
}

fn parse_page(bytes: &[u8]) -> Option<(Page<'_>, usize)> {
    if bytes.len() < HEADER_BYTES || &bytes[..4] != CAPTURE || bytes[4] != 0 {
        return None;
    }
    let segments = usize::from(bytes[HEADER_BYTES - 1]);
    let lacing = bytes.get(HEADER_BYTES..HEADER_BYTES + segments)?;
    let body_len: usize = lacing.iter().map(|value| usize::from(*value)).sum();
    let length = HEADER_BYTES + segments + body_len;
    let page = bytes.get(..length)?;
    let stored = u32::from_le_bytes(page[CRC_OFFSET..CRC_OFFSET + 4].try_into().ok()?);
    // The CRC covers the page with its own field read as zero.
    let crc_field = CRC_OFFSET..CRC_OFFSET + 4;
    let computed = page.iter().enumerate().fold(0, |crc, (index, byte)| {
        crc_step(crc, if crc_field.contains(&index) { 0 } else { *byte })
    });
    if stored != computed {
        return None;
    }
    Some((
        Page {
            granule: u64::from_le_bytes(page[6..14].try_into().ok()?),
            continued: page[5] & FLAG_CONTINUED != 0,
            lacing,
            body: &page[HEADER_BYTES + segments..],
        },
        length,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets_of(bytes: &[u8]) -> Vec<(Vec<u8>, u64)> {
        let mut packets = Vec::new();
        let mut partial = Vec::new();
        for page in pages(bytes) {
            for (piece, ends) in page.pieces() {
                partial.extend_from_slice(piece);
                if ends {
                    packets.push((std::mem::take(&mut partial), page.granule));
                }
            }
        }
        packets
    }

    #[test]
    fn the_crc_matches_the_ogg_reference_value() {
        // CRC-32/MPEG-2 without the inversions, as Ogg uses it: "123456789" → 0x89A1897F.
        assert_eq!(crc(b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn packets_come_back_in_order_with_their_page_granule() {
        let audio: Vec<Vec<u8>> = (0..120u32)
            .map(|index| vec![index as u8; (index as usize * 7) % 600 + 1])
            .collect();
        let bytes = write(
            7,
            &[b"head", b"tags"],
            audio.iter().enumerate().map(|(index, data)| Packet {
                data,
                granule: (index as u64 + 1) * 960,
            }),
        );
        let packets = packets_of(&bytes);
        assert_eq!(packets.len(), 122);
        assert_eq!(packets[0], (b"head".to_vec(), 0));
        assert_eq!(packets[1].0, b"tags");
        for (read, written) in packets[2..].iter().zip(&audio) {
            assert_eq!(&read.0, written);
        }
        assert_eq!(
            pages(&bytes).last().map(|page| page.granule),
            Some(120 * 960)
        );
    }

    #[test]
    fn a_packet_of_exactly_255_bytes_gets_a_terminating_zero_segment() {
        let data = vec![9u8; 255];
        let bytes = write(
            1,
            &[b"h"],
            [Packet {
                data: &data,
                granule: 960,
            }],
        );
        assert_eq!(packets_of(&bytes)[1].0, data);
    }

    #[test]
    fn a_corrupted_page_stops_the_walk() {
        let data = vec![1u8; 10];
        let mut bytes = write(
            1,
            &[b"h"],
            [Packet {
                data: &data,
                granule: 960,
            }],
        );
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        assert_eq!(pages(&bytes).count(), 1);
    }
}
