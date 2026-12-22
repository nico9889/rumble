//! How much memory an animated image takes once decoded, read from its structure alone.
//!
//! gpui decodes every frame of a GIF or WebP to a full picture and keeps them all, so a file of a few kilobytes can take
//! gigabytes. Its GIF decoder also has two traits a file can use against it: after an error it never reaches the end and
//! tries again forever, and it can lose its place, reading data as frames that are not there. So a GIF is accepted only if
//! it is complete and free of the errors that decoder reports. The compressed pictures are read to check their codes, but
//! no pixel is written.

/// The memory of one decoded picture.
pub(super) fn picture_bytes(width: u32, height: u32) -> usize {
    (width as usize).saturating_mul(height as usize).saturating_mul(4)
}

/// Adds up decoded pictures, up to a limit.
struct Budget {
    used: usize,
    limit: usize,
}

impl Budget {
    fn new(limit: usize) -> Self {
        Self { used: 0, limit }
    }

    fn spend(&mut self, bytes: usize) -> Option<()> {
        self.used = self.used.checked_add(bytes).filter(|used| *used <= self.limit)?;
        Some(())
    }
}

/// Reads a file from its beginning. Every method returns `None` at the end.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn byte(&mut self) -> Option<u8> {
        self.array().map(|[byte]| byte)
    }
}

/// The memory all frames of a GIF take. `None` if it is more than `limit`, or if the file is cut or damaged.
pub(super) fn gif_decoded_bytes(file: &[u8], limit: usize) -> Option<usize> {
    const IMAGE: u8 = 0x2c;
    const EXTENSION: u8 = 0x21;
    const TRAILER: u8 = 0x3b;
    const CONTROL: u8 = 0xf9;
    /// Plain text, comments and data of applications.
    const OTHER_EXTENSIONS: [u8; 3] = [0x01, 0xfe, 0xff];

    let mut file = Reader(file);
    let _signature = file.take(6)?;
    let [width_low, width_high, height_low, height_high, flags, _background, _aspect] = file.array()?;
    let side = |low, high| u32::from(u16::from_le_bytes([low, high]));
    let canvas = picture_bytes(side(width_low, width_high), side(height_low, height_high));
    skip_color_table(&mut file, flags)?;

    let mut budget = Budget::new(limit);
    loop {
        match file.byte()? {
            IMAGE => {
                let [_, _, _, _, width_low, width_high, height_low, height_high, flags] = file.array()?;
                // The decoder also needs room for the frame's own pixels, which may be more than the canvas.
                let frame = picture_bytes(side(width_low, width_high), side(height_low, height_high));
                budget.spend(canvas.max(frame))?;
                skip_color_table(&mut file, flags)?;
                let mut codes = LzwCodes::new(file.byte()?)?;
                while let Some(data) = sub_block(&mut file)? {
                    codes.check(data)?;
                }
            }
            EXTENSION => {
                let kind = file.byte()?;
                let mut last_length = 0;
                while let Some(data) = sub_block(&mut file)? {
                    last_length = data.len();
                }
                let valid = if kind == CONTROL { last_length == 4 } else { OTHER_EXTENSIONS.contains(&kind) };
                valid.then_some(())?;
            }
            TRAILER => return Some(budget.used),
            _ => return None,
        }
    }
}

fn skip_color_table(file: &mut Reader<'_>, flags: u8) -> Option<()> {
    if flags & 0x80 != 0 {
        file.take(3 << ((flags & 0b111) + 1))?;
    }
    Some(())
}

/// The next piece of a block's data; `Some(None)` after the last one.
fn sub_block<'a>(file: &mut Reader<'a>) -> Option<Option<&'a [u8]>> {
    match file.byte()? {
        0 => Some(None),
        length => file.take(usize::from(length)).map(Some),
    }
}

/// Follows the codes of a compressed GIF picture to find one that means nothing.
struct LzwCodes {
    min_size: u8,
    size: u8,
    /// The code the next entry of the decoder's table gets.
    next: u16,
    /// The first code after the table was cleared adds no entry.
    first: bool,
    ended: bool,
    bits: u32,
    bit_count: u8,
}

impl LzwCodes {
    const MAX_SIZE: u8 = 12;
    const TABLE_FULL: u16 = 1 << Self::MAX_SIZE;

    fn new(min_size: u8) -> Option<Self> {
        let mut codes = Self { min_size, size: 0, next: 0, first: true, ended: false, bits: 0, bit_count: 0 };
        (1..Self::MAX_SIZE).contains(&min_size).then(|| {
            codes.clear();
            codes
        })
    }

    fn clear(&mut self) {
        self.size = self.min_size + 1;
        self.next = (1 << self.min_size) + 2;
        self.first = true;
    }

    /// Checks the next piece of the data; `None` at a code that is not in the table.
    fn check(&mut self, data: &[u8]) -> Option<()> {
        for &byte in data {
            // The decoder ignores what follows the end code.
            if self.ended {
                break;
            }
            self.bits |= u32::from(byte) << self.bit_count;
            self.bit_count += 8;
            while self.bit_count >= self.size && !self.ended {
                let code = (self.bits & ((1 << self.size) - 1)) as u16;
                self.bits >>= self.size;
                self.bit_count -= self.size;
                self.follow(code)?;
            }
        }
        Some(())
    }

    fn follow(&mut self, code: u16) -> Option<()> {
        let clear = 1 << self.min_size;
        if code == clear {
            self.clear();
        } else if code == clear + 1 {
            self.ended = true;
        } else if self.first {
            (code < self.next).then_some(())?;
            self.first = false;
        } else {
            // The entry about to be made may already be used.
            (code <= self.next).then_some(())?;
            if self.next < Self::TABLE_FULL {
                if self.next >= (1 << self.size) - 1 && self.size < Self::MAX_SIZE {
                    self.size += 1;
                }
                self.next += 1;
            }
        }
        Some(())
    }
}

/// The memory all frames of a WebP of size `canvas` take, one if it is not animated. `None` if it is more than `limit`, or
/// if a picture inside is larger than the canvas.
pub(super) fn webp_decoded_bytes(file: &[u8], canvas: (u32, u32), limit: usize) -> Option<usize> {
    let picture = picture_bytes(canvas.0, canvas.1);
    let mut frames = Budget::new(limit);
    let mut file = Reader(file);
    let _header = file.take(12)?;
    while let Some((name, data)) = webp_chunk(&mut file) {
        if name == *b"ANMF" {
            // The decoder would look for the next frame at another place than here.
            data.len().is_multiple_of(2).then_some(())?;
            frames.spend(picture)?;
            let mut frame = Reader(data);
            let _position = frame.take(16);
            while let Some(chunk) = webp_chunk(&mut frame) {
                lossy_picture_fits(chunk, canvas)?;
            }
        } else {
            lossy_picture_fits((name, data), canvas)?;
        }
    }
    if frames.used == 0 {
        frames.spend(picture)?;
    }
    Some(frames.used)
}

/// The next chunk, as much of it as there is.
fn webp_chunk<'a>(file: &mut Reader<'a>) -> Option<([u8; 4], &'a [u8])> {
    let name = file.array()?;
    let length = u32::from_le_bytes(file.array()?) as usize;
    let data = file.0.get(..length).unwrap_or(file.0);
    file.0 = file.0.get(length.saturating_add(length % 2)..).unwrap_or_default();
    Some((name, data))
}

/// A lossy picture has its size written inside too, and the decoder makes room for that one before it compares them.
fn lossy_picture_fits((name, data): ([u8; 4], &[u8]), canvas: (u32, u32)) -> Option<()> {
    if name != *b"VP8 " {
        return Some(());
    }
    // Shorter than its header: the decoder refuses it as well.
    let Some(&[width_low, width_high, height_low, height_high]) = data.get(6..10) else { return Some(()) };
    let side = |low, high| u32::from(u16::from_le_bytes([low, high]) & 0x3fff);
    (side(width_low, width_high) <= canvas.0 && side(height_low, height_high) <= canvas.1).then_some(())
}

#[cfg(test)]
pub(crate) mod test_support {
    /// A GIF of black pictures.
    pub(crate) fn gif(width: u16, height: u16, frames: usize) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut file);
        let picture = image::RgbaImage::from_pixel(width.into(), height.into(), image::Rgba([0, 0, 0, 255]));
        encoder.encode_frame(image::Frame::new(picture.clone())).unwrap();
        drop(encoder);
        // The other frames are copies of the first, so that a large animation is made at once.
        assert_eq!(file.pop(), Some(0x3b));
        let first = file.iter().position(|byte| *byte == 0x21).unwrap();
        let frame = file[first..].to_vec();
        for _ in 1..frames {
            file.extend_from_slice(&frame);
        }
        file.push(0x3b);
        file
    }

    pub(crate) fn webp_chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = name.to_vec();
        chunk.extend_from_slice(&(data.len() as u32).to_le_bytes());
        chunk.extend_from_slice(data);
        chunk.resize(chunk.len().next_multiple_of(2), 0);
        chunk
    }

    pub(crate) fn webp_file(width: u32, height: u32, chunks: &[Vec<u8>]) -> Vec<u8> {
        let side = |side: u32| (side - 1).to_le_bytes();
        let mut header = vec![0b10, 0, 0, 0];
        header.extend_from_slice(&side(width)[..3]);
        header.extend_from_slice(&side(height)[..3]);
        let mut content = b"WEBP".to_vec();
        content.extend(webp_chunk(b"VP8X", &header));
        content.extend(webp_chunk(b"ANIM", &[0; 6]));
        content.extend(chunks.concat());
        webp_chunk(b"RIFF", &content)
    }

    /// An animated WebP whose frames are one pixel on a large canvas.
    pub(crate) fn webp(width: u32, height: u32, frames: usize) -> Vec<u8> {
        let mut still = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(1, 1).write_to(&mut still, image::ImageFormat::WebP).unwrap();
        // What follows the `RIFF` header is the picture's own chunk.
        let mut frame = vec![0; 16];
        frame.extend_from_slice(&still.into_inner()[12..]);
        webp_file(width, height, &vec![webp_chunk(b"ANMF", &frame); frames])
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{gif, webp, webp_chunk, webp_file};
    use super::*;
    use image::AnimationDecoder;
    use std::io::Cursor;

    const HEAD: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff";
    /// One pixel: clear, 0, end.
    const FRAME: &[u8] = b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0";

    fn gif_of(parts: &[&[u8]]) -> Vec<u8> {
        [&[HEAD], parts].concat().concat()
    }

    /// How many frames gpui gets from a GIF, and whether it gets to the end.
    fn decode(file: &[u8]) -> (usize, bool) {
        let frames = image::codecs::gif::GifDecoder::new(Cursor::new(file)).unwrap().into_frames();
        let results: Vec<_> = frames.take(1000).map(|frame| frame.is_ok()).collect();
        (results.iter().filter(|ok| **ok).count(), results.len() < 1000)
    }

    #[test]
    fn the_frames_counted_are_those_decoded() {
        let noise = image::RgbaImage::from_fn(97, 61, |x, y| {
            let value = (x * 7919 + y * y * 104_729) ^ (x * y);
            image::Rgba([value as u8, (value >> 5) as u8, (value >> 9) as u8, 255])
        });
        let mut detailed = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut detailed).encode_frames(vec![image::Frame::new(noise); 5]).unwrap();
        for (file, width, height) in [(gif(20, 10, 1), 20, 10), (gif(300, 200, 7), 300, 200), (detailed, 97, 61), (gif_of(&[FRAME, FRAME, b";"]), 1, 1)] {
            let (frames, ended) = decode(&file);
            assert!(frames > 0 && ended);
            assert_eq!(gif_decoded_bytes(&file, usize::MAX), Some(frames * picture_bytes(width, height)));
        }
    }

    #[test]
    fn the_limit_is_what_all_frames_take_together() {
        let file = gif(20, 10, 3);
        assert_eq!(gif_decoded_bytes(&file, 2400), Some(2400));
        assert_eq!(gif_decoded_bytes(&file, 2399), None);
        let file = webp(20, 10, 3);
        assert_eq!(webp_decoded_bytes(&file, (20, 10), 2400), Some(2400));
        assert_eq!(webp_decoded_bytes(&file, (20, 10), 2399), None);
    }

    #[test]
    fn a_frame_larger_than_the_canvas_counts_as_it_is() {
        let mut frame = FRAME.to_vec();
        frame[5..9].copy_from_slice(&[0xff; 4]);
        assert_eq!(gif_decoded_bytes(&gif_of(&[&frame, b";"]), 1 << 30), None);
    }

    #[test]
    fn a_gif_the_decoder_never_finishes_is_refused() {
        let cut = gif_of(&[FRAME, &FRAME[..12]]);
        let files = [gif_of(&[FRAME, FRAME]), gif_of(&[FRAME, b"\x99", FRAME, b";"]), gif_of(&[FRAME, b"\x21\xf9\x03\0\0\0\0", FRAME, b";"]), cut];
        for file in files {
            assert!(!decode(&file).1, "the decoder ends now: this check may be too strict");
            assert_eq!(gif_decoded_bytes(&file, usize::MAX), None);
        }
    }

    /// After an invalid code the decoder goes back in the file without going back to the state it had there, so it can take
    /// a byte of the data for a length and find frames where the file's structure has none.
    #[test]
    fn frames_hidden_behind_an_invalid_code_are_refused() {
        // The first piece only clears the table: the decoder reads on into the second one, where the error is.
        const FIRST: u8 = 0x24;
        let mut second = [0xff; 20];
        // Back at the first piece, it skips what was left of the second one, and finds the end of the picture here.
        second[11] = 0;
        // Codes it had already read are wrong too. Back once more, it takes the first piece for a length.
        let padding = usize::from(FIRST) - 1 - second.len() - 1;
        let third = [&vec![0xff; padding][..], &[0], &FRAME.repeat(12), b";"].concat();
        let file = gif_of(&[&FRAME[..11], &[1, FIRST], &[second.len() as u8], &second, &[third.len() as u8], &third, b"\0;"]);
        assert_eq!(decode(&file), (12, true), "the decoder finds them");
        assert_eq!(gif_decoded_bytes(&file, usize::MAX), None);
    }

    #[test]
    fn the_webp_frames_counted_are_those_decoded() {
        let file = webp(20, 10, 4);
        let decoded = image::codecs::webp::WebPDecoder::new(Cursor::new(&file)).unwrap().into_frames().collect_frames().unwrap();
        assert_eq!(decoded.len(), 4);
        assert_eq!(webp_decoded_bytes(&file, (20, 10), usize::MAX), Some(3200));

        let mut still = Cursor::new(Vec::new());
        image::RgbaImage::new(20, 10).write_to(&mut still, image::ImageFormat::WebP).unwrap();
        assert_eq!(webp_decoded_bytes(&still.into_inner(), (20, 10), usize::MAX), Some(800));
    }

    #[test]
    fn a_webp_picture_larger_than_the_canvas_is_refused() {
        let lossy = webp_chunk(b"VP8 ", b"\0\0\0\x9d\x01\x2a\xff\x3f\xff\x3f");
        let framed = webp_chunk(b"ANMF", &[&[0; 16][..], &lossy].concat());
        for chunk in [lossy, framed] {
            assert_eq!(webp_decoded_bytes(&webp_file(20, 10, &[chunk]), (20, 10), usize::MAX), None);
        }
    }

    #[test]
    fn no_cut_file_makes_the_check_fail() {
        for file in [gif(20, 10, 3), webp(20, 10, 3)] {
            for end in 0..file.len() {
                assert_eq!(gif_decoded_bytes(&file[..end], usize::MAX), None);
                webp_decoded_bytes(&file[..end], (20, 10), usize::MAX);
            }
        }
    }
}
