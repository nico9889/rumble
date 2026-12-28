//! A WAV file with 16 bits in stereo, whose header is right at each [`WavFile::flush`].

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

use crate::audio::SAMPLE_RATE;
use crate::audio::convert::StereoSample;

const HEADER: u64 = 44;
const BYTES_PER_SAMPLE: u64 = 4;

/// The most samples a file can have, since it says its own size in 32 bits.
pub const MAX_SAMPLES: u64 = (u32::MAX as u64 - HEADER) / BYTES_PER_SAMPLE;

pub struct WavFile {
    file: File,
    waiting: Vec<u8>,
    /// How many samples there are, those that wait included.
    length: u64,
}

impl WavFile {
    pub fn new(file: File) -> io::Result<Self> {
        let mut new = Self { file, waiting: Vec::new(), length: 0 };
        new.flush()?;
        Ok(new)
    }

    /// The caller keeps to [`MAX_SAMPLES`].
    pub fn write(&mut self, samples: &[StereoSample<i16>]) {
        self.waiting.extend(samples.as_flattened().iter().flat_map(|sample| sample.to_le_bytes()));
        self.length += samples.len() as u64;
    }

    /// Adds silence, which takes no room on the disk where the system allows it.
    pub fn write_silence(&mut self, length: u64) -> io::Result<()> {
        self.write_waiting()?;
        self.length += length;
        self.file.seek(SeekFrom::Start(self.end())).map(drop)
    }

    /// Brings the file up to date, so that it can be played as it is.
    pub fn flush(&mut self) -> io::Result<()> {
        self.write_waiting()?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.header())?;
        // Silence at the end is in the file only now.
        self.file.set_len(self.end())?;
        self.file.seek(SeekFrom::Start(self.end())).map(drop)
    }

    fn write_waiting(&mut self) -> io::Result<()> {
        self.file.write_all(&self.waiting)?;
        self.waiting.clear();
        Ok(())
    }

    fn end(&self) -> u64 {
        HEADER + self.length * BYTES_PER_SAMPLE
    }

    fn header(&self) -> [u8; HEADER as usize] {
        let bytes = (self.length * BYTES_PER_SAMPLE) as u32;
        let mut header = [0; HEADER as usize];
        let mut rest = &mut header[..];
        let mut put = |field: &[u8]| {
            let (now, later) = std::mem::take(&mut rest).split_at_mut(field.len());
            now.copy_from_slice(field);
            rest = later;
        };
        put(b"RIFF");
        put(&(bytes + HEADER as u32 - 8).to_le_bytes());
        put(b"WAVEfmt ");
        put(&16u32.to_le_bytes());
        // PCM, two channels.
        put(&[1, 0, 2, 0]);
        put(&SAMPLE_RATE.to_le_bytes());
        put(&(SAMPLE_RATE * BYTES_PER_SAMPLE as u32).to_le_bytes());
        put(&[BYTES_PER_SAMPLE as u8, 0, 16, 0]);
        put(b"data");
        put(&bytes.to_le_bytes());
        header
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The sound of a file, up to where its header says that it ends.
    pub fn decode(file: &[u8]) -> Vec<StereoSample<i16>> {
        let number = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        assert_eq!((&file[..4], &file[8..16], &file[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!((number(20), number(24), number(28), number(32)), (0x0002_0001, 48_000, 192_000, 0x0010_0004));
        assert_eq!(number(4), number(40) + 36);
        let data = &file[44..44 + number(40) as usize];
        data.as_chunks::<4>().0.iter().map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]).collect()
    }

    #[test]
    fn it_can_be_read_after_each_flush() {
        let path = std::env::temp_dir().join(format!("rumble-wav-{}.wav", uuid::Uuid::new_v4()));
        let read = || decode(&std::fs::read(&path).unwrap());
        let mut file = WavFile::new(File::create(&path).unwrap()).unwrap();
        assert!(read().is_empty());
        file.write(&[[1, -1], [2, -2]]);
        file.flush().unwrap();
        assert_eq!(read(), [[1, -1], [2, -2]]);
        file.write_silence(3).unwrap();
        assert_eq!(read().len(), 2, "not said yet");
        file.write(&[[5, 6]]);
        file.write_silence(1).unwrap();
        file.flush().unwrap();
        assert_eq!(read(), [[1, -1], [2, -2], [0, 0], [0, 0], [0, 0], [5, 6], [0, 0]]);
        std::fs::remove_file(path).unwrap();
    }
}
