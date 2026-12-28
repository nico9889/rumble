//! The thread that writes a recording: puts the voices in their places and hands them to the files.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{io, thread};

use super::file_names::{safe, Folder};
use super::track::{Kind, Track};
use super::{Layout, News, Notice, Outcome, Person, Plan};
use crate::audio::SAMPLE_RATE;
use crate::audio::convert::StereoSample;
use crate::audio::tap::{samples_since, Block, LeftOut};

/// How often the writer looks for something to do.
const PAUSE: Duration = Duration::from_millis(20);

/// How often the files are brought up to date: the most that is lost if rumble dies, and a little.
const FLUSH_EVERY: Duration = Duration::from_secs(1);

/// How far the mix stays behind, for the voices that come later than others: half a second.
const MIX_DELAY: u64 = SAMPLE_RATE as u64 / 2;

/// In bits per second: of the mix, and of one person.
const MIX_BITRATE: i32 = 96_000;
const VOICE_BITRATE: i32 = 64_000;

/// The most people who get a file. A server can invent as many as it likes, and each file stays open.
const MAX_PEOPLE: usize = 200;

/// Where the voices come from.
pub struct Voices {
    pub blocks: rtrb::Consumer<Block>,
    pub notices: mpsc::Receiver<Notice>,
    pub left_out: LeftOut,
    pub begun: Instant,
}

/// Writes until nobody sends any more, or until it cannot go on.
pub fn run(plan: Plan, voices: Voices, tell: &impl Fn(News)) -> Outcome {
    let since = voices.begun;
    let mut problem = None;
    let place = match Files::create(&plan) {
        Ok(mut files) => {
            tell(News::Started { since, place: files.place() });
            let mut written = write_all(&mut files, voices.blocks, &voices.notices, since, &mut problem);
            if written.is_ok() {
                // Everybody's file is as long as the recording.
                written = files.go_on_until(samples_since(since, Instant::now()));
            }
            let place = files.place();
            let finished = files.finish();
            problem = written.and(finished).err().map(|e| describe(&e)).or(problem);
            place.exists().then_some(place)
        }
        Err(e) => {
            problem = Some(describe(&e));
            None
        }
    };
    if let Some(problem) = &problem {
        tracing::warn!("the recording ended: {problem}");
    }
    Outcome { place, problem, left_out: voices.left_out.duration() }
}

fn write_all(
    files: &mut Files,
    mut blocks: rtrb::Consumer<Block>,
    notices: &mpsc::Receiver<Notice>,
    begun: Instant,
    problem: &mut Option<String>,
) -> io::Result<()> {
    let mut flushed = Instant::now();
    // How many notices are applied.
    let mut noted = 0;
    loop {
        // Asked first: whatever was sent before the end is then found below.
        let is_over = blocks.is_abandoned();
        // Then these, so that the voices from before each of them are among those below.
        let mut waiting: VecDeque<_> = notices.try_iter().collect();
        let mut apply = |files: &mut Files, notice| {
            match notice {
                Notice::Here { session, person } => files.arrived(session, person),
                Notice::Gone { session } => files.left(session),
                Notice::Problem(reason) => *problem = Some(reason),
            }
        };
        let ready = blocks.slots();
        for block in blocks.read_chunk(ready).expect("they are ready") {
            // The same session can be somebody else before and after a notice.
            while noted < block.notes {
                noted += 1;
                if let Some(notice) = waiting.pop_front().or_else(|| notices.try_recv().ok()) {
                    apply(files, notice);
                }
            }
            files.write(&block)?;
        }
        noted += waiting.len() as u64;
        waiting.into_iter().for_each(|notice| apply(files, notice));
        if is_over {
            return Ok(());
        }
        files.keep_up_with(samples_since(begun, Instant::now()))?;
        if flushed.elapsed() >= FLUSH_EVERY {
            flushed = Instant::now();
            files.flush()?;
        }
        thread::sleep(PAUSE);
    }
}

/// An error of the disk, for the user.
fn describe(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "The disk is full.".to_string(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => "Rumble can't write in this folder.".to_string(),
        io::ErrorKind::NotFound => "The folder is no longer there.".to_string(),
        _ => format!("The files could not be written: {e}"),
    }
}

/// The files of a recording, according to its layout.
enum Files {
    Mixed(Mixed),
    Separate(Separate),
}

impl Files {
    fn create(plan: &Plan) -> io::Result<Self> {
        let now = chrono::Local::now();
        // First the date, so that the files sort by it.
        let name = format!("{} {}", now.format("%Y-%m-%d %H-%M-%S"), safe(&plan.title));
        let kind = |bitrate| Kind { format: plan.format, bitrate, date: now.format("%Y-%m-%d").to_string() };
        match plan.layout {
            Layout::Mixed => {
                std::fs::create_dir_all(&plan.folder)?;
                let mut folder = Folder::new(plan.folder.clone());
                let mut track = Track::new(kind(MIX_BITRATE), name);
                let place = track.open(&mut folder)?;
                Ok(Self::Mixed(Mixed { folder, track, place, mix: Vec::new(), ends: HashMap::new(), ready: Vec::new() }))
            }
            Layout::Separate => {
                let folder = Folder::create(&plan.folder, &name)?;
                Ok(Self::Separate(Separate { folder, kind: kind(VOICE_BITRATE), people: Vec::new(), sessions: HashMap::new(), here: HashMap::new() }))
            }
        }
    }

    fn place(&self) -> PathBuf {
        match self {
            Self::Mixed(mixed) => mixed.place.clone(),
            Self::Separate(separate) => separate.folder.path().to_path_buf(),
        }
    }

    fn arrived(&mut self, session: u32, person: Person) {
        match self {
            Self::Mixed(_) => {}
            Self::Separate(separate) => {
                separate.here.insert(session, person);
            }
        }
    }

    fn left(&mut self, session: u32) {
        match self {
            Self::Mixed(mixed) => {
                mixed.ends.remove(&session);
            }
            Self::Separate(separate) => {
                separate.here.remove(&session);
                separate.sessions.remove(&session);
            }
        }
    }

    fn write(&mut self, block: &Block) -> io::Result<()> {
        match self {
            Self::Mixed(mixed) => {
                mixed.add(block);
                Ok(())
            }
            Self::Separate(separate) => separate.write(block),
        }
    }

    /// The recording is at `now`, and voices may still come that are a little older.
    fn keep_up_with(&mut self, now: u64) -> io::Result<()> {
        match self {
            Self::Mixed(mixed) => mixed.write_until(now.saturating_sub(MIX_DELAY)),
            Self::Separate(_) => Ok(()),
        }
    }

    /// Fills everything up to `end`, the end of the recording.
    fn go_on_until(&mut self, end: u64) -> io::Result<()> {
        match self {
            Self::Mixed(mixed) => mixed.write_until(end.max(mixed.track.end() + mixed.mix.len() as u64)),
            Self::Separate(separate) => {
                let end = separate.people.iter().map(|(_, track)| track.end()).fold(end, u64::max);
                separate.people.iter_mut().try_for_each(|(_, track)| track.silence_until(end, &mut separate.folder))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Mixed(mixed) => mixed.track.flush(),
            Self::Separate(separate) => separate.people.iter_mut().try_for_each(|(_, track)| track.flush()),
        }
    }

    /// Completes each file, also after an error in another one.
    fn finish(self) -> io::Result<()> {
        match self {
            Self::Mixed(mixed) => mixed.track.finish(),
            Self::Separate(Separate { folder, people, .. }) => {
                if people.is_empty() {
                    // Nobody spoke: an empty folder is of no use. It is not removed if it has something in it.
                    return std::fs::remove_dir(folder.path());
                }
                people.into_iter().map(|(_, track)| track.finish()).fold(Ok(()), io::Result::and)
            }
        }
    }
}

/// All voices in one track.
struct Mixed {
    folder: Folder,
    track: Track,
    place: PathBuf,
    /// The sum of the voices from the end of `track` on, with room for more than 16 bits.
    mix: Vec<StereoSample<i32>>,
    /// Where the voice of each session ends, so that none is laid over itself.
    ends: HashMap<u32, u64>,
    /// Reused for each piece that is written.
    ready: Vec<StereoSample<i16>>,
}

impl Mixed {
    fn add(&mut self, block: &Block) {
        let end = self.ends.entry(block.session).or_default();
        let start = block.start.max(*end).max(self.track.end());
        *end = start + block.samples().len() as u64;
        let at = (start - self.track.end()) as usize;
        if self.mix.len() < at + block.samples().len() {
            self.mix.resize(at + block.samples().len(), [0; 2]);
        }
        for (sum, sample) in self.mix[at..].iter_mut().zip(block.samples()) {
            *sum = [sum[0] + i32::from(sample[0]), sum[1] + i32::from(sample[1])];
        }
    }

    fn write_until(&mut self, position: u64) -> io::Result<()> {
        let length = usize::try_from(position.saturating_sub(self.track.end())).unwrap_or(usize::MAX).min(self.mix.len());
        self.ready.clear();
        self.ready.extend(self.mix.drain(..length).map(|sum| sum.map(|side| side.clamp(i16::MIN.into(), i16::MAX.into()) as i16)));
        self.track.write(&self.ready, &mut self.folder)?;
        self.track.silence_until(position, &mut self.folder)
    }
}

/// A track for each person who has spoken.
struct Separate {
    folder: Folder,
    kind: Kind,
    people: Vec<(Person, Track)>,
    /// Which of `people` each session is, once they have spoken.
    sessions: HashMap<u32, usize>,
    /// Who is on the server.
    here: HashMap<u32, Person>,
}

impl Separate {
    fn write(&mut self, block: &Block) -> io::Result<()> {
        let Some(index) = self.track_of(block.session) else { return Ok(()) };
        let track = &mut self.people[index].1;
        track.silence_until(block.start, &mut self.folder)?;
        track.write(block.samples(), &mut self.folder)
    }

    /// The track of whoever has `session`: their own from before if they come back, or a new one.
    fn track_of(&mut self, session: u32) -> Option<usize> {
        if let Some(index) = self.sessions.get(&session) {
            return Some(*index);
        }
        let person = self.here.get(&session).cloned().unwrap_or_else(|| Person { name: format!("User {session}"), certificate: None });
        // Two who are here at the same time are two people, whatever they say of themselves.
        let is_free = |index: &usize| !self.sessions.values().any(|taken| taken == index);
        let known = self.people.iter().position(|(other, _)| is_same(other, &person)).filter(is_free);
        let index = match known {
            Some(index) => index,
            None if self.people.len() < MAX_PEOPLE => {
                let track = Track::new(self.kind.clone(), safe(&person.name));
                self.people.push((person, track));
                self.people.len() - 1
            }
            None => return None,
        };
        self.sessions.insert(session, index);
        Some(index)
    }
}

/// Whether both are the same person: by the certificate, or by the name of those who have none.
fn is_same(one: &Person, other: &Person) -> bool {
    match (&one.certificate, &other.certificate) {
        (Some(one), Some(other)) => one == other,
        (None, None) => one.name == other.name,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::audio::tap::Tap;
    use crate::recording::opus_file::tests::{decode as decode_opus, level, tone};
    use crate::recording::tests::TempFolder;
    use crate::recording::wav_file::tests::decode;
    use crate::recording::{Format, Recording};

    fn plan(layout: Layout, format: Format, folder: &Path) -> Plan {
        Plan { layout, format, folder: folder.to_path_buf(), title: "My/Server".into() }
    }

    fn person(name: &str) -> Person {
        Person { name: name.into(), certificate: None }
    }

    fn block(tap: &Tap, session: u32, start: u64, value: i16) -> Block {
        let mut block = tap.block(session, start);
        (0..960).for_each(|_| block.push([value, -value]));
        block
    }

    fn files(layout: Layout, format: Format, temp: &TempFolder) -> (Files, Tap) {
        (Files::create(&plan(layout, format, temp.path())).unwrap(), Tap::new(Instant::now()).0)
    }

    #[test]
    fn a_mix_has_every_voice_at_its_moment() {
        let temp = TempFolder::new();
        let (mut files, tap) = files(Layout::Mixed, Format::Wav, &temp);
        for (session, start, value) in [(1, 0, 100), (2, 0, 20), (1, 960, 30_000), (2, 960, 30_000), (2, 960, 5)] {
            files.write(&block(&tap, session, start, value)).unwrap();
        }
        files.keep_up_with(MIX_DELAY + 1000).unwrap();
        files.write(&block(&tap, 3, 500, 7)).unwrap();
        files.keep_up_with(MIX_DELAY + 100_000).unwrap();
        files.go_on_until(5000).unwrap();
        let place = files.place();
        files.finish().unwrap();
        let mix = decode(&std::fs::read(&place).unwrap());
        assert_eq!(mix.len(), 100_000);
        assert_eq!((mix[0], mix[959]), ([120, -120], [120, -120]));
        assert_eq!((mix[960], mix[999]), ([i16::MAX, i16::MIN], [i16::MAX, i16::MIN]), "too loud, not turned around");
        assert_eq!(mix[1920], [5 + 7, -12], "a voice that follows itself, and one that came too late");
        assert_eq!((mix[1960], mix[2880]), ([5, -5], [0, 0]));
        let name = place.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(" My_Server.wav") && name.len() == "2026-12-28 21-30-05 My_Server.wav".len(), "{name}");
    }

    #[test]
    fn everybody_who_speaks_has_a_file_as_long_as_the_recording() {
        let temp = TempFolder::new();
        let (mut files, tap) = files(Layout::Separate, Format::Wav, &temp);
        files.arrived(1, person("Anna"));
        files.arrived(2, person("Marco"));
        files.arrived(3, person("Silent"));
        files.write(&block(&tap, 1, 0, 1)).unwrap();
        files.write(&block(&tap, 2, 4800, 2)).unwrap();
        files.write(&block(&tap, 1, 4800, 3)).unwrap();
        files.flush().unwrap();
        files.go_on_until(9600).unwrap();
        let place = files.place();
        files.finish().unwrap();
        let read = |name: &str| decode(&std::fs::read(place.join(name)).unwrap());
        let (anna, marco) = (read("Anna.wav"), read("Marco.wav"));
        assert_eq!((anna.len(), marco.len(), std::fs::read_dir(&place).unwrap().count()), (9600, 9600, 2));
        assert_eq!((anna[0], anna[960], anna[4800], anna[5760]), ([1, -1], [0, 0], [3, -3], [0, 0]));
        assert_eq!((marco[0], marco[4799], marco[4800], marco[5760]), ([0, 0], [0, 0], [2, -2], [0, 0]));
    }

    #[test]
    fn who_comes_back_goes_on_in_the_same_file_and_two_at_once_do_not_share_one() {
        let temp = TempFolder::new();
        let (mut files, tap) = files(Layout::Separate, Format::Wav, &temp);
        let anna = |name: &str| Person { name: name.into(), certificate: Some("a".into()) };
        let speak = |files: &mut Files, session, start| files.write(&block(&tap, session, start, 1)).unwrap();
        files.arrived(1, anna("Anna"));
        speak(&mut files, 1, 0);
        files.left(1);
        files.arrived(2, anna("Anna away"));
        speak(&mut files, 2, 2000);
        files.arrived(3, anna("Anna"));
        speak(&mut files, 3, 4000);
        files.arrived(4, person("Anna"));
        speak(&mut files, 4, 4000);
        speak(&mut files, 5, 4000);
        let place = files.place();
        files.finish().unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&place).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["Anna (1).wav", "Anna (2).wav", "Anna.wav", "User 5.wav"]);
        assert_eq!(decode(&std::fs::read(place.join("Anna.wav")).unwrap()).len(), 2960);
    }

    #[test]
    fn a_server_that_invents_people_does_not_open_files_without_end() {
        let temp = TempFolder::new();
        let (mut files, tap) = files(Layout::Separate, Format::Wav, &temp);
        for session in 0..MAX_PEOPLE as u32 + 50 {
            files.write(&block(&tap, session, 0, 1)).unwrap();
        }
        assert_eq!(std::fs::read_dir(files.place()).unwrap().count(), MAX_PEOPLE);
    }

    /// Records with the thread and all, and returns what it told.
    fn record(plan: Plan, talk: impl FnOnce(&mut Recording)) -> Vec<News> {
        let (tell, told) = mpsc::channel();
        let mut recording = Recording::start(plan, move |news| tell.send(news).unwrap()).unwrap();
        talk(&mut recording);
        drop(recording);
        told.iter().collect()
    }

    #[test]
    fn a_recording_is_complete_when_it_says_that_it_has_ended() {
        let temp = TempFolder::new();
        let news = record(plan(Layout::Separate, Format::Opus, &temp.path().join("new")), |recording| {
            recording.arrived(1, person("Anna"));
            for (index, samples) in tone(48_000).chunks(960).enumerate() {
                let mut block = recording.tap.block(1, index as u64 * 960);
                samples.iter().for_each(|sample| block.push(*sample));
                recording.tap.keep(block);
            }
        });
        let [News::Started { place, .. }, News::Ended(outcome)] = &news[..] else { panic!("{news:?}") };
        assert_eq!(*outcome, Outcome { place: Some(place.clone()), problem: None, left_out: Duration::ZERO });
        let anna = decode_opus(&std::fs::read(place.join("Anna.opus")).unwrap());
        assert!(anna.len() >= 48_000 && level(&anna[..48_000]) > 5000.0);
    }

    #[test]
    fn a_voice_is_of_whoever_had_the_session_when_it_was_heard() {
        let temp = TempFolder::new();
        // All at once, so that the writer finds the voices and the notices together.
        let news = record(plan(Layout::Separate, Format::Wav, temp.path()), |recording| {
            for (index, name) in ["Anna", "Marco", "Anna"].into_iter().enumerate() {
                recording.arrived(3, person(name));
                let block = block(&recording.tap, 3, index as u64 * 960, index as i16 + 1);
                recording.tap.keep(block);
                recording.left(3);
            }
        });
        let News::Ended(Outcome { place: Some(place), .. }) = &news[1] else { panic!("{news:?}") };
        let read = |name: &str| decode(&std::fs::read(place.join(name)).unwrap());
        assert_eq!(std::fs::read_dir(place).unwrap().count(), 2);
        let (anna, marco) = (read("Anna.wav"), read("Marco.wav"));
        assert_eq!((anna[0], anna[960], anna[1920]), ([1, -1], [0, 0], [3, -3]));
        assert_eq!((marco[0], marco[960], marco[1920]), ([0, 0], [2, -2], [0, 0]));
    }

    #[test]
    fn a_folder_where_nobody_spoke_is_not_left_behind() {
        let temp = TempFolder::new();
        let news = record(plan(Layout::Separate, Format::Opus, temp.path()), |_| {});
        assert!(matches!(&news[1], News::Ended(Outcome { place: None, problem: None, .. })), "{news:?}");
        assert!(temp.files().is_empty());
    }

    #[test]
    fn a_folder_that_cannot_be_made_ends_it_at_once() {
        let temp = TempFolder::new();
        std::fs::write(temp.path().join("file"), "").unwrap();
        let is_abandoned = Arc::new(std::sync::atomic::AtomicBool::default());
        let news = record(plan(Layout::Mixed, Format::Wav, &temp.path().join("file/below")), |recording| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !recording.tap.is_abandoned() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            is_abandoned.store(recording.tap.is_abandoned(), std::sync::atomic::Ordering::Relaxed);
        });
        assert!(is_abandoned.load(std::sync::atomic::Ordering::Relaxed), "or nobody would know");
        assert!(matches!(&news[..], [News::Ended(Outcome { place: None, problem: Some(_), .. })]), "{news:?}");
    }

    #[test]
    fn the_reason_for_an_end_is_told() {
        let temp = TempFolder::new();
        let (tell, told) = mpsc::channel();
        let recording = Recording::start(plan(Layout::Mixed, Format::Opus, temp.path()), move |news| tell.send(news).unwrap()).unwrap();
        recording.end_because("Because.".into());
        let news: Vec<_> = told.iter().collect();
        assert!(matches!(&news[1], News::Ended(Outcome { place: Some(_), problem: Some(reason), .. }) if reason == "Because."), "{news:?}");
    }
}
