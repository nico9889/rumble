//! Opus in an Ogg file (RFC 3533 and RFC 7845), written so that what is on the disk can be played at any moment.

use std::io::{self, Write};

use mumble_client::codec::{Bitrate, Channels, Encoder, OpusError, Preset};

use crate::audio::convert::StereoSample;
use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};

/// The samples at the start that a player leaves out: the delay of libopus' encoder at 48 kHz (`OPUS_GET_LOOKAHEAD`).
pub const PRE_SKIP: u64 = 312;

/// A page is written when it has this many packets: 1 s, the most that is lost if rumble dies.
const PACKETS_IN_A_PAGE: usize = 50;

/// The most entries that the length table of a page can have.
const MAX_LACING: usize = 255;

/// 20 ms of digital silence in stereo.
const SILENT_PACKET: [u8; 3] = [0xfc, 0xff, 0xfe];

/// After this many silent frames the encoder has nothing left to say, and [`SILENT_PACKET`] takes over.
const FADING_FRAMES: u64 = 10;

/// The longest Opus frame.
const MAX_PACKET: usize = 1275;

const FIRST_PAGE: u8 = 2;
const LAST_PAGE: u8 = 4;

/// What a file says about itself, in short texts.
#[derive(Debug, Clone, Copy)]
pub struct Tags<'a> {
    pub title: &'a str,
    pub date: &'a str,
}

pub struct OpusFile<W> {
    pages: Pages<W>,
    encoder: Encoder,
    /// Less than a frame.
    waiting: Vec<StereoSample<i16>>,
    /// How many samples were given, silent ones too.
    length: u64,
    packet: Box<[u8; MAX_PACKET]>,
}

impl<W: Write> OpusFile<W> {
    pub fn new(file: W, bitrate: i32, tags: Tags<'_>) -> io::Result<Self> {
        let mut encoder = Encoder::new(Channels::Stereo, SAMPLE_RATE, Preset::Audio).map_err(codec_error)?;
        encoder.set_bitrate(Bitrate::Bits(bitrate)).map_err(codec_error)?;
        let mut pages = Pages::new(file, rand::random());
        pages.write_alone(&head(), FIRST_PAGE)?;
        pages.write_alone(&comments(tags), 0)?;
        Ok(Self { pages, encoder, waiting: Vec::with_capacity(FRAME_SAMPLES), length: 0, packet: Box::new([0; MAX_PACKET]) })
    }

    pub fn write(&mut self, mut samples: &[StereoSample<i16>]) -> io::Result<()> {
        self.length += samples.len() as u64;
        while !samples.is_empty() {
            let (now, later) = samples.split_at(samples.len().min(FRAME_SAMPLES - self.waiting.len()));
            self.waiting.extend_from_slice(now);
            samples = later;
            if self.waiting.len() == FRAME_SAMPLES {
                self.encode_waiting()?;
            }
        }
        Ok(())
    }

    /// Adds silence, however long, at next to no cost.
    pub fn write_silence(&mut self, length: u64) -> io::Result<()> {
        const SILENCE: [StereoSample<i16>; FRAME_SAMPLES] = [[0; 2]; FRAME_SAMPLES];
        let mut left = length;
        let to_a_frame = (FRAME_SAMPLES - self.waiting.len()) % FRAME_SAMPLES;
        let encoded = left.min(to_a_frame as u64 + FADING_FRAMES * FRAME_SAMPLES as u64);
        left -= encoded;
        let mut encoded = encoded as usize;
        while encoded > 0 {
            let part = encoded.min(FRAME_SAMPLES);
            self.write(&SILENCE[..part])?;
            encoded -= part;
        }
        let frames = left / FRAME_SAMPLES as u64;
        if frames > 0 {
            for _ in 0..frames {
                self.pages.add(&SILENT_PACKET)?;
            }
            self.length += frames * FRAME_SAMPLES as u64;
            // What comes next must not build on what was before the silence, which the decoder has forgotten.
            self.encoder.reset().map_err(codec_error)?;
        }
        self.write(&SILENCE[..(left % FRAME_SAMPLES as u64) as usize])
    }

    /// Hands to the system all that is complete.
    pub fn flush(&mut self) -> io::Result<()> {
        self.pages.write_page(0, None)
    }

    pub fn finish(mut self) -> io::Result<()> {
        // The encoder gives everything back `PRE_SKIP` samples late.
        let end = PRE_SKIP + self.length;
        while self.pages.packets * (FRAME_SAMPLES as u64) < end {
            self.waiting.resize(FRAME_SAMPLES, [0; 2]);
            let length = self.encode()?;
            // The page stays open: it may be the last one, which says so.
            self.pages.make_room(length)?;
            self.pages.put(&self.packet[..length]);
        }
        self.pages.write_page(LAST_PAGE, Some(end))
    }

    fn encode_waiting(&mut self) -> io::Result<()> {
        let length = self.encode()?;
        self.pages.add(&self.packet[..length])
    }

    fn encode(&mut self) -> io::Result<usize> {
        let length = self.encoder.encode_i16(self.waiting.as_flattened(), &mut self.packet[..]).map_err(codec_error)?;
        self.waiting.clear();
        Ok(length)
    }
}

fn codec_error(e: OpusError) -> io::Error {
    io::Error::other(e)
}

/// The identification header.
fn head() -> Vec<u8> {
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend((PRE_SKIP as u16).to_le_bytes());
    head.extend(SAMPLE_RATE.to_le_bytes());
    // No gain, and the ordinary order of two channels.
    head.extend([0, 0, 0]);
    head
}

fn comments(tags: Tags<'_>) -> Vec<u8> {
    let mut comments = b"OpusTags".to_vec();
    put_text(&mut comments, "rumble");
    let fields = [format!("TITLE={}", tags.title), format!("DATE={}", tags.date)];
    comments.extend((fields.len() as u32).to_le_bytes());
    fields.iter().for_each(|field| put_text(&mut comments, field));
    comments
}

fn put_text(comments: &mut Vec<u8>, text: &str) {
    comments.extend((text.len() as u32).to_le_bytes());
    comments.extend(text.as_bytes());
}

/// Packets on their way into the pages of an Ogg stream.
struct Pages<W> {
    file: W,
    serial: u32,
    sequence: u32,
    /// How many audio packets there are, those that wait included.
    packets: u64,
    waiting_packets: usize,
    lacing: Vec<u8>,
    body: Vec<u8>,
    page: Vec<u8>,
}

impl<W: Write> Pages<W> {
    fn new(file: W, serial: u32) -> Self {
        Self { file, serial, sequence: 0, packets: 0, waiting_packets: 0, lacing: Vec::new(), body: Vec::new(), page: Vec::new() }
    }

    /// Writes a header, which has pages of its own.
    fn write_alone(&mut self, header: &[u8], flags: u8) -> io::Result<()> {
        assert!(header.len() < 255 * MAX_LACING, "a header of {} bytes needs more than a page", header.len());
        self.lace(header);
        self.write(flags, 0)
    }

    /// Adds an audio packet, and writes the page if it is full.
    fn add(&mut self, packet: &[u8]) -> io::Result<()> {
        self.make_room(packet.len())?;
        self.put(packet);
        if self.waiting_packets == PACKETS_IN_A_PAGE { self.write_page(0, None) } else { Ok(()) }
    }

    /// Writes the page if a packet with `length` bytes does not fit in it.
    fn make_room(&mut self, length: usize) -> io::Result<()> {
        if self.lacing.len() + length / 255 + 1 > MAX_LACING { self.write_page(0, None) } else { Ok(()) }
    }

    fn put(&mut self, packet: &[u8]) {
        self.lace(packet);
        self.packets += 1;
        self.waiting_packets += 1;
    }

    fn lace(&mut self, packet: &[u8]) {
        self.lacing.extend(std::iter::repeat_n(255, packet.len() / 255));
        self.lacing.push((packet.len() % 255) as u8);
        self.body.extend_from_slice(packet);
    }

    /// Writes the packets that wait, if there are any. The page ends at the sample `end`, or with its last packet.
    fn write_page(&mut self, flags: u8, end: Option<u64>) -> io::Result<()> {
        if self.waiting_packets == 0 {
            return Ok(());
        }
        self.waiting_packets = 0;
        self.write(flags, end.unwrap_or(self.packets * FRAME_SAMPLES as u64))
    }

    fn write(&mut self, flags: u8, position: u64) -> io::Result<()> {
        self.page.clear();
        self.page.extend(b"OggS\0");
        self.page.push(flags);
        self.page.extend(position.to_le_bytes());
        self.page.extend(self.serial.to_le_bytes());
        self.page.extend(self.sequence.to_le_bytes());
        // The checksum is made with zeros in its place.
        self.page.extend([0; 4]);
        self.page.push(self.lacing.len() as u8);
        self.page.append(&mut self.lacing);
        self.page.append(&mut self.body);
        let checksum = checksum(&self.page);
        self.page[22..26].copy_from_slice(&checksum.to_le_bytes());
        self.sequence += 1;
        self.file.write_all(&self.page)?;
        self.file.flush()
    }
}

/// The CRC of Ogg: polynomial 0x04c11db7, not reflected, beginning with 0.
fn checksum(page: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = (index as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 0x8000_0000 == 0 { value << 1 } else { (value << 1) ^ 0x04c1_1db7 };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    page.iter().fold(0, |crc, byte| (crc << 8) ^ TABLE[((crc >> 24) as u8 ^ byte) as usize])
}

#[cfg(test)]
pub mod tests {
    use mumble_client::codec::Decoder;

    use super::*;

    /// The sound of a file that may end anywhere, as a player has it. Panics if what is there breaks the format.
    pub fn decode(mut file: &[u8]) -> Vec<StereoSample<i16>> {
        let mut decoder = Decoder::new(Channels::Stereo, SAMPLE_RATE).unwrap();
        let (mut samples, mut end, mut sequence) = (Vec::new(), 0, 0);
        while file.len() >= 27 {
            assert_eq!(&file[..5], b"OggS\0");
            let segments = file[26] as usize;
            if file.len() < 27 + segments {
                break;
            }
            let lacing = &file[27..27 + segments];
            let length = 27 + segments + lacing.iter().map(|&length| usize::from(length)).sum::<usize>();
            if file.len() < length {
                break;
            }
            let mut page = file[..length].to_vec();
            page[22..26].fill(0);
            assert_eq!(checksum(&page).to_le_bytes(), file[22..26]);
            assert_eq!(u32::from_le_bytes(file[18..22].try_into().unwrap()), sequence);
            let mut body = &file[27 + segments..length];
            if sequence >= 2 {
                end = u64::from_le_bytes(file[6..14].try_into().unwrap());
                for packet in lacing.split_inclusive(|&length| length < 255) {
                    let (packet, rest) = body.split_at(packet.iter().map(|&length| usize::from(length)).sum());
                    body = rest;
                    let mut frame = [0; FRAME_SAMPLES * 2];
                    assert_eq!(decoder.decode_i16(packet, &mut frame, false).unwrap(), FRAME_SAMPLES);
                    samples.extend_from_slice(frame.as_chunks::<2>().0);
                }
            }
            sequence += 1;
            file = &file[length..];
        }
        samples.truncate(end as usize);
        samples.drain(..samples.len().min(PRE_SKIP as usize));
        samples
    }

    pub fn tone(length: usize) -> Vec<StereoSample<i16>> {
        (0..length).map(|n| [((n as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 8000.0) as i16; 2]).collect()
    }

    /// How loud `samples` are.
    pub fn level(samples: &[StereoSample<i16>]) -> f64 {
        (samples.iter().map(|sample| f64::from(sample[0]).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    fn file(write: impl FnOnce(&mut OpusFile<&mut Vec<u8>>)) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut file = OpusFile::new(&mut bytes, 64_000, Tags { title: "Anna", date: "2026-12-28" }).unwrap();
        write(&mut file);
        file.finish().unwrap();
        bytes
    }

    #[test]
    fn it_has_as_many_samples_as_were_written_each_in_its_place() {
        for length in [0, 1, 647, 648, 649, 960, 48_000, 50_001] {
            assert_eq!(decode(&file(|file| file.write(&tone(length)).unwrap())).len(), length, "{length}");
        }
        let written = tone(48_000);
        let read = decode(&file(|file| file.write(&written).unwrap()));
        let off_by = |shift: usize| {
            let differences: Vec<_> = read[shift..].iter().zip(&written).map(|(read, written)| [read[0].saturating_sub(written[0]); 2]).collect();
            level(&differences)
        };
        assert!(off_by(0) < 300.0, "{}", off_by(0));
        assert!(off_by(0) < off_by(10), "{} {}", off_by(0), off_by(10));
    }

    #[test]
    fn long_silence_costs_little_and_moves_nothing() {
        let hour = 3600 * u64::from(SAMPLE_RATE);
        let bytes = file(|file| {
            file.write(&tone(10_000)).unwrap();
            file.write_silence(hour).unwrap();
            file.write(&tone(10_000)).unwrap();
        });
        assert!(bytes.len() < 1_000_000, "{}", bytes.len());
        let read = decode(&bytes);
        let second = 10_000 + hour as usize;
        assert_eq!(read.len(), second + 10_000);
        assert!(level(&read[..10_000]) > 5000.0);
        assert!(read[20_000..second - 200].iter().all(|sample| *sample == [0, 0]));
        assert!(level(&read[second..]) > 5000.0);
        assert!(level(&read[second - 100..second]) < 700.0, "{}", level(&read[second - 100..second]));
    }

    #[test]
    fn a_file_cut_anywhere_plays_up_to_there() {
        let bytes = file(|file| {
            file.write(&tone(100_000)).unwrap();
            file.write_silence(100_000).unwrap();
        });
        let whole = decode(&bytes);
        for cut in (0..bytes.len()).step_by(97) {
            let part = decode(&bytes[..cut]);
            assert!(whole.starts_with(&part), "cut at {cut}");
        }
        assert!(decode(&bytes[..bytes.len() - 1]).len() > 140_000);
    }

    #[test]
    fn loud_noise_fits_in_the_pages() {
        let noise: Vec<_> = (0..200_000).map(|_| [rand::random(), rand::random()]).collect();
        let mut bytes = Vec::new();
        let mut file = OpusFile::new(&mut bytes, 510_000, Tags { title: "", date: "" }).unwrap();
        file.write(&noise).unwrap();
        file.finish().unwrap();
        assert_eq!(decode(&bytes).len(), noise.len());
    }
}
