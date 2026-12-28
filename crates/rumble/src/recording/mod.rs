//! Records what is said (PLAN.md STEP 13): from the voices `audio::tap` takes to files on the disk.
//!
//! A thread of its own writes them, so that a slow disk holds up nothing else. The network thread decides when there is a
//! recording (`net::recorder`), because the server must have told everybody before a sample is kept.

mod file_names;
mod opus_file;
mod track;
mod wav_file;
mod writer;

use std::path::PathBuf;
use std::sync::{mpsc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use std::{io, thread};

use serde::{Deserialize, Serialize};

use crate::audio::tap::Tap;

/// How the voices are laid out in files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// All in one.
    #[default]
    Mixed,
    /// One for each person.
    Separate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// In an Ogg file.
    #[default]
    Opus,
    Wav,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Wav => "wav",
        }
    }
}

/// A recording to be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub layout: Layout,
    pub format: Format,
    /// Where its file or its folder goes. Made if it is not there.
    pub folder: PathBuf,
    /// The name of the server.
    pub title: String,
}

/// Who a voice belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    /// The hash of the certificate, by which somebody is known again under another name.
    pub certificate: Option<String>,
}

/// What becomes of a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// It has begun, at `since`, and goes to `place`.
    Started { since: Instant, place: PathBuf },
    /// It is over, and its files are complete.
    Ended(Outcome),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The file, or the folder with a file for each person. `None` if there is nothing to keep.
    pub place: Option<PathBuf>,
    /// Why it ended, if the user did not end it.
    pub problem: Option<String>,
    /// How much sound is missing because the disk did not keep up.
    pub left_out: Duration,
}

/// What the writer is told beside the voices.
enum Notice {
    Here { session: u32, person: Person },
    Gone { session: u32 },
    Problem(String),
}

/// A running recording. It ends when this is dropped; the writer then completes the files.
pub struct Recording {
    pub tap: Tap,
    notices: mpsc::Sender<Notice>,
}

impl Recording {
    /// Begins now. `tell` hears what becomes of it, on another thread.
    pub fn start(plan: Plan, tell: impl Fn(News) + Send + 'static) -> io::Result<Self> {
        let begun = Instant::now();
        let (tap, blocks, left_out) = Tap::new(begun);
        let (notices, incoming) = mpsc::channel();
        let unfinished = Unfinished::new();
        thread::Builder::new().name("recording".to_string()).spawn(move || {
            let outcome = writer::run(plan, writer::Voices { blocks, notices: incoming, left_out, begun }, &tell);
            drop(unfinished);
            tell(News::Ended(outcome));
        })?;
        Ok(Self { tap, notices })
    }

    /// `session` is `person` from now on.
    pub fn arrived(&mut self, session: u32, person: Person) {
        self.notify(Notice::Here { session, person });
    }

    pub fn left(&mut self, session: u32) {
        self.notify(Notice::Gone { session });
    }

    /// Ends it for a reason that the user did not choose.
    pub fn end_because(mut self, problem: String) {
        self.notify(Notice::Problem(problem));
    }

    fn notify(&mut self, notice: Notice) {
        self.tap.note();
        // A writer that is gone has told why, and `tap` shows it.
        let _ = self.notices.send(notice);
    }
}

/// How many recordings are not completely on the disk.
static UNFINISHED: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Counts as one of [`UNFINISHED`] while it lives.
struct Unfinished;

impl Unfinished {
    fn new() -> Self {
        *UNFINISHED.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        *UNFINISHED.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        UNFINISHED.1.notify_all();
    }
}

/// Waits until the files of a recording that has ended are complete, so that rumble can quit. Not longer than `timeout`.
pub fn wait_until_written(timeout: Duration) {
    let unfinished = UNFINISHED.0.lock().unwrap_or_else(PoisonError::into_inner);
    let (unfinished, _) = UNFINISHED.1.wait_timeout_while(unfinished, timeout, |count| *count > 0).unwrap_or_else(PoisonError::into_inner);
    if *unfinished > 0 {
        tracing::warn!("quitting before a recording was complete");
    }
}

#[cfg(test)]
pub mod tests {
    use std::path::Path;

    use super::*;

    /// A folder that goes away with the test.
    pub struct TempFolder(PathBuf);

    impl TempFolder {
        pub fn new() -> Self {
            let path = std::env::temp_dir().join(format!("rumble-recording-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        /// The names of what is in it, sorted.
        pub fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }

        pub fn read(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.0.join(name)).unwrap()
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
