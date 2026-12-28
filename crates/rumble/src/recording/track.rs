//! One voice, or the mix of all, from the start of the recording to its end.

use std::fs::File;
use std::io;
use std::path::PathBuf;

use super::file_names::Folder;
use super::opus_file::{OpusFile, Tags};
use super::wav_file::{self, WavFile};
use super::Format;
use crate::audio::SAMPLE_RATE;
use crate::audio::convert::StereoSample;

/// When a WAV file ends and the next part begins: after 6 h, before it reaches the 4 GB it can have.
const WAV_PART: u64 = 6 * 3600 * SAMPLE_RATE as u64;
const _: () = assert!(WAV_PART < wav_file::MAX_SAMPLES);

/// What the files of a track are like.
#[derive(Debug, Clone)]
pub struct Kind {
    pub format: Format,
    /// Of Opus, in bits per second.
    pub bitrate: i32,
    /// When the recording began, for the people who read it.
    pub date: String,
}

pub struct Track {
    kind: Kind,
    /// The name of its files without an extension, safe as a file name.
    name: String,
    file: Option<Sink>,
    /// The first of its files.
    first: Option<PathBuf>,
    parts: u64,
    part_length: u64,
    end: u64,
}

enum Sink {
    Opus(Box<OpusFile<File>>),
    Wav(WavFile),
}

impl Track {
    pub fn new(kind: Kind, name: String) -> Self {
        let part_length = match kind.format {
            Format::Opus => u64::MAX,
            Format::Wav => WAV_PART,
        };
        Self { kind, name, file: None, first: None, parts: 0, part_length, end: 0 }
    }

    /// How long it is, in samples.
    pub fn end(&self) -> u64 {
        self.end
    }

    pub fn write(&mut self, mut samples: &[StereoSample<i16>], folder: &mut Folder) -> io::Result<()> {
        while !samples.is_empty() {
            let (file, room) = self.file(folder)?;
            let (now, later) = samples.split_at(samples.len().min(usize::try_from(room).unwrap_or(usize::MAX)));
            match file {
                Sink::Opus(file) => file.write(now)?,
                Sink::Wav(file) => file.write(now),
            }
            samples = later;
            self.end += now.len() as u64;
        }
        Ok(())
    }

    /// Adds silence up to `position`, if the track does not go so far yet.
    pub fn silence_until(&mut self, position: u64, folder: &mut Folder) -> io::Result<()> {
        while self.end < position {
            let missing = position - self.end;
            let (file, room) = self.file(folder)?;
            let length = missing.min(room);
            match file {
                Sink::Opus(file) => file.write_silence(length)?,
                Sink::Wav(file) => file.write_silence(length)?,
            }
            self.end += length;
        }
        Ok(())
    }

    /// Makes the first file of the track before there is anything to write.
    pub fn open(&mut self, folder: &mut Folder) -> io::Result<PathBuf> {
        self.file(folder)?;
        Ok(self.first.clone().expect("made above"))
    }

    pub fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            Some(Sink::Opus(file)) => file.flush(),
            Some(Sink::Wav(file)) => file.flush(),
            None => Ok(()),
        }
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.finish_part()
    }

    /// The file for what comes next, and how many samples still go into it.
    fn file(&mut self, folder: &mut Folder) -> io::Result<(&mut Sink, u64)> {
        if self.parts > 0 && self.end >= self.parts.saturating_mul(self.part_length) {
            self.finish_part()?;
        }
        if self.file.is_none() {
            let name = if self.parts == 0 { self.name.clone() } else { format!("{} (part {})", self.name, self.parts + 1) };
            let (file, path) = folder.create_file(&name, self.kind.format.extension())?;
            self.first.get_or_insert(path);
            self.file = Some(match self.kind.format {
                Format::Opus => Sink::Opus(Box::new(OpusFile::new(file, self.kind.bitrate, Tags { title: &name, date: &self.kind.date })?)),
                Format::Wav => Sink::Wav(WavFile::new(file)?),
            });
            self.parts += 1;
        }
        let room = self.parts.saturating_mul(self.part_length) - self.end;
        Ok((self.file.as_mut().expect("made above"), room))
    }

    fn finish_part(&mut self) -> io::Result<()> {
        match self.file.take() {
            Some(Sink::Opus(file)) => file.finish(),
            Some(Sink::Wav(mut file)) => file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::tests::TempFolder;
    use crate::recording::wav_file::tests::decode;

    #[test]
    fn a_long_wav_track_goes_on_in_another_file() {
        let temp = TempFolder::new();
        let mut folder = Folder::new(temp.path().to_path_buf());
        let kind = Kind { format: Format::Wav, bitrate: 0, date: String::new() };
        let mut track = Track { part_length: 10, ..Track::new(kind, "Anna".into()) };
        track.silence_until(8, &mut folder).unwrap();
        track.write(&[[1, 1], [2, 2], [3, 3]], &mut folder).unwrap();
        track.silence_until(30, &mut folder).unwrap();
        track.silence_until(5, &mut folder).unwrap();
        assert_eq!(track.end(), 30);
        track.finish().unwrap();
        assert_eq!(temp.files(), ["Anna (part 2).wav", "Anna (part 3).wav", "Anna.wav"]);
        assert_eq!(decode(&temp.read("Anna.wav"))[8..], [[1, 1], [2, 2]]);
        assert_eq!(decode(&temp.read("Anna (part 2).wav"))[..2], [[3, 3], [0, 0]]);
        assert_eq!(decode(&temp.read("Anna (part 3).wav")).len(), 10);
    }
}
