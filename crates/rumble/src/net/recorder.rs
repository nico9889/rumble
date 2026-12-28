//! Decides when there is a recording (PLAN.md STEP 13).
//!
//! Nothing is kept before the server has told everybody: rumble says that it records, and waits until the server passes that
//! on, which it does to the sender too. The same goes for each new connection to it while a recording runs. A server that
//! does not allow it answers with a kick, so one that has said so before is not asked.

use std::collections::HashMap;
use std::time::Duration;

use mumble_client::mumble_proto::tcp::UserState;
use tokio::time::Instant;

use crate::audio::tap::Tap;
use crate::net::event::NetEvent;
use crate::recording::{Person, Plan, Recording};

/// How long the server has to answer.
const PATIENCE: Duration = Duration::from_secs(5);

const NO_ANSWER: &str = "The server did not confirm that it told the others.";
const NOT_ALLOWED: &str = "This server does not allow recording.";
const NO_VOICE: &str = "There is no voice on this connection.";

/// What the server is to be told: whether the local user records.
pub(super) type Announcement = bool;

type Events = async_channel::Sender<NetEvent>;

/// The recording of the local user. It outlives a connection that comes back, and ends when it is dropped.
#[derive(Default)]
pub(super) struct Recorder {
    state: State,
    /// Who is on the server, by session.
    people: HashMap<u32, Person>,
    /// The server lets nobody hear the local user.
    silenced: Silenced,
    /// The server of this connection has said that nobody may record.
    is_forbidden: bool,
}

#[derive(Default)]
enum State {
    #[default]
    Off,
    /// The server has not answered yet.
    Asked { plan: Plan, until: Instant },
    On { recording: Recording, told: Told },
}

/// Whether the server has told the others on this connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    Yes,
    /// It has until then.
    Expected(Instant),
    /// There is no connection.
    Disconnected,
}

#[derive(Debug, Clone, Copy, Default)]
struct Silenced {
    muted: bool,
    suppressed: bool,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &self.state {
            State::Off => "off",
            State::Asked { .. } => "asked",
            State::On { .. } => "on",
        };
        f.debug_struct("Recorder").field("state", &state).field("people", &self.people.len()).finish_non_exhaustive()
    }
}

impl Recorder {
    /// Asks for a recording as in `plan`, unless there is one.
    pub(super) fn start(&mut self, plan: Plan, now: Instant, events: &Events) -> Option<Announcement> {
        if !matches!(self.state, State::Off) {
            return None;
        }
        if self.is_forbidden {
            let _ = events.try_send(NetEvent::RecordingRefused(NOT_ALLOWED.to_string()));
            return None;
        }
        self.state = State::Asked { plan, until: now + PATIENCE };
        Some(true)
    }

    /// Ends the recording at the user's wish. The server is to be told in any case.
    pub(super) fn stop(&mut self) {
        self.state = State::Off;
    }

    /// The way in for the voices, while they may be recorded.
    pub(super) fn tap(&mut self) -> Option<&mut Tap> {
        match &mut self.state {
            State::On { recording, told: Told::Yes } => Some(&mut recording.tap),
            _ => None,
        }
    }

    /// Whether the others hear what the local user says.
    pub(super) fn i_am_heard(&self) -> bool {
        !(self.silenced.muted || self.silenced.suppressed)
    }

    /// Takes note of a user who is new or changed. `my_session` is the local user's.
    pub(super) fn user_state(&mut self, state: &UserState, my_session: u32, events: &Events) -> Option<Announcement> {
        let session = state.session?;
        let person = self.people.entry(session).or_insert_with(|| Person { name: String::new(), certificate: None });
        if let Some(name) = &state.name {
            person.name.clone_from(name);
        }
        if let Some(hash) = state.hash.as_ref().filter(|hash| !hash.is_empty()) {
            // The first one counts, as in the roster.
            person.certificate.get_or_insert_with(|| hash.clone());
        }
        if let (State::On { recording, .. }, true) = (&mut self.state, state.name.is_some() || state.hash.is_some()) {
            recording.arrived(session, person.clone());
        }
        if session != my_session {
            return None;
        }
        self.silenced.muted = state.mute.unwrap_or(self.silenced.muted);
        self.silenced.suppressed = state.suppress.unwrap_or(self.silenced.suppressed);
        self.told(state.recording?, events)
    }

    /// The server has told everybody whether the local user records.
    fn told(&mut self, records: bool, events: &Events) -> Option<Announcement> {
        match (&mut self.state, records) {
            (State::Asked { .. }, true) => self.begin(events),
            (State::On { told, .. }, true) => {
                *told = Told::Yes;
                None
            }
            (State::On { told: Told::Yes, .. }, false) => self.end("The server ended the recording.", events),
            (State::Off | State::Asked { .. } | State::On { .. }, _) => None,
        }
    }

    fn begin(&mut self, events: &Events) -> Option<Announcement> {
        let State::Asked { plan, .. } = std::mem::take(&mut self.state) else { return None };
        let news = events.clone();
        // The channel has no limit, so this never waits.
        match Recording::start(plan, move |event| drop(news.try_send(NetEvent::Recording(event)))) {
            Ok(mut recording) => {
                for (session, person) in &self.people {
                    recording.arrived(*session, person.clone());
                }
                self.state = State::On { recording, told: Told::Yes };
                None
            }
            Err(e) => {
                let _ = events.try_send(NetEvent::RecordingRefused(e.to_string()));
                Some(false)
            }
        }
    }

    pub(super) fn user_removed(&mut self, session: u32) {
        self.people.remove(&session);
        if let State::On { recording, .. } = &mut self.state {
            recording.left(session);
        }
    }

    /// The server has said whether it allows recording. It says so at the start of each connection.
    pub(super) fn configured(&mut self, allowed: Option<bool>, events: &Events) -> Option<Announcement> {
        self.is_forbidden = allowed.map_or(self.is_forbidden, |allowed| !allowed);
        if self.is_forbidden {
            return self.end(NOT_ALLOWED, events);
        }
        matches!(self.state, State::On { told: Told::Expected(_), .. }).then_some(true)
    }

    /// A connection is up. Without a voice there is nothing to record.
    pub(super) fn connected(&mut self, has_voice: bool, now: Instant, events: &Events) {
        self.silenced = Silenced::default();
        self.is_forbidden = false;
        if let State::On { told, .. } = &mut self.state {
            *told = Told::Expected(now + PATIENCE);
        }
        if !has_voice {
            self.end(NO_VOICE, events);
        }
    }

    /// The connection is over. Perhaps it comes back, and the recording goes on in the same files.
    pub(super) fn disconnected(&mut self, events: &Events) {
        let people = std::mem::take(&mut self.people);
        match &mut self.state {
            State::Off => {}
            State::Asked { .. } => {
                self.end(NO_ANSWER, events);
            }
            State::On { recording, told } => {
                *told = Told::Disconnected;
                people.keys().for_each(|session| recording.left(*session));
            }
        }
    }

    /// Looks whether the time for an answer is over, or the files cannot be written any more.
    pub(super) fn tick(&mut self, now: Instant, events: &Events) -> Option<Announcement> {
        match &self.state {
            State::Asked { until, .. } | State::On { told: Told::Expected(until), .. } if now >= *until => self.end(NO_ANSWER, events),
            // Its writer has told why.
            State::On { recording, .. } if recording.tap.is_abandoned() => {
                self.state = State::Off;
                Some(false)
            }
            _ => None,
        }
    }

    /// Ends whatever there is because of `problem`.
    fn end(&mut self, problem: &str, events: &Events) -> Option<Announcement> {
        match std::mem::take(&mut self.state) {
            State::Off => return None,
            State::Asked { .. } => {
                let _ = events.try_send(NetEvent::RecordingRefused(problem.to_string()));
            }
            State::On { recording, .. } => recording.end_because(problem.to_string()),
        }
        Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::tests::TempFolder;
    use crate::recording::{Format, Layout, News};

    const ME: u32 = 7;

    struct Test {
        recorder: Recorder,
        events: Events,
        told: async_channel::Receiver<NetEvent>,
        temp: TempFolder,
        now: Instant,
    }

    impl Test {
        fn new() -> Self {
            let (events, told) = async_channel::unbounded();
            Self { recorder: Recorder::default(), events, told, temp: TempFolder::new(), now: Instant::now() }
        }

        fn start(&mut self) -> Option<Announcement> {
            let plan = Plan { layout: Layout::Mixed, format: Format::Wav, folder: self.temp.path().to_path_buf(), title: "Test".into() };
            self.recorder.start(plan, self.now, &self.events)
        }

        fn said_about(&mut self, session: u32, recording: Option<bool>) -> Option<Announcement> {
            let state = UserState { session: Some(session), name: Some("n".into()), recording, ..Default::default() };
            self.recorder.user_state(&state, ME, &self.events)
        }

        fn running() -> Self {
            let mut test = Self::new();
            assert_eq!(test.start(), Some(true));
            assert_eq!(test.said_about(ME, Some(true)), None);
            assert!(test.recorder.tap().is_some());
            assert!(matches!(test.next(), NetEvent::Recording(News::Started { .. })));
            test
        }

        fn next(&self) -> NetEvent {
            self.told.recv_blocking().unwrap()
        }

        fn refused(&self, reason: &str) {
            assert_eq!(self.told.try_recv(), Ok(NetEvent::RecordingRefused(reason.into())));
        }

        fn ended(&mut self, reason: Option<&str>) {
            assert!(self.recorder.tap().is_none() && matches!(self.recorder.state, State::Off));
            let NetEvent::Recording(News::Ended(outcome)) = self.next() else { panic!("it goes on") };
            assert_eq!(outcome.problem.as_deref(), reason);
        }
    }

    #[test]
    fn nothing_is_taken_before_the_server_has_told_everybody() {
        let mut test = Test::new();
        assert_eq!(test.start(), Some(true));
        assert_eq!(test.start(), None, "already asked");
        assert!(test.recorder.tap().is_none());
        assert_eq!(test.said_about(3, Some(true)), None);
        assert_eq!(test.said_about(ME, None), None);
        assert!(test.recorder.tap().is_none() && test.temp.files().is_empty());
        test.said_about(ME, Some(true));
        assert!(test.recorder.tap().is_some());
        assert!(matches!(test.next(), NetEvent::Recording(News::Started { .. })));
        test.recorder.stop();
        test.ended(None);
        assert_eq!(test.temp.files().len(), 1);
    }

    #[test]
    fn without_an_answer_or_a_permission_there_is_no_recording() {
        let mut test = Test::new();
        test.start();
        assert_eq!(test.recorder.tick(test.now + PATIENCE / 2, &test.events), None);
        assert_eq!(test.recorder.tick(test.now + PATIENCE, &test.events), Some(false));
        test.refused(NO_ANSWER);
        test.start();
        assert_eq!(test.recorder.configured(Some(false), &test.events), Some(false));
        test.refused(NOT_ALLOWED);
        assert_eq!(test.start(), None, "that would be a kick");
        test.refused(NOT_ALLOWED);
        test.recorder.connected(true, test.now, &test.events);
        assert_eq!(test.start(), Some(true));
        // A server that does not allow it kicks.
        test.recorder.disconnected(&test.events);
        test.refused(NO_ANSWER);
        assert_eq!(test.said_about(ME, Some(true)), None, "too late");
        assert!(test.recorder.tap().is_none() && test.temp.files().is_empty());
    }

    #[test]
    fn it_waits_for_the_next_connection_and_for_its_server() {
        let mut test = Test::running();
        assert_eq!(test.recorder.configured(Some(true), &test.events), None, "told already");
        test.recorder.disconnected(&test.events);
        assert!(test.recorder.tap().is_none());
        assert_eq!(test.recorder.tick(test.now + 100 * PATIENCE, &test.events), None);
        test.recorder.connected(true, test.now, &test.events);
        assert!(test.recorder.tap().is_none());
        assert_eq!(test.recorder.configured(None, &test.events), Some(true));
        test.said_about(ME, Some(true));
        assert!(test.recorder.tap().is_some() && test.told.is_empty());

        test.recorder.disconnected(&test.events);
        test.recorder.connected(true, test.now, &test.events);
        assert_eq!(test.recorder.tick(test.now + PATIENCE, &test.events), Some(false));
        test.ended(Some(NO_ANSWER));
    }

    #[test]
    fn a_connection_that_does_not_allow_it_or_has_no_voice_ends_it() {
        let mut test = Test::running();
        test.recorder.disconnected(&test.events);
        test.recorder.connected(true, test.now, &test.events);
        assert_eq!(test.recorder.configured(Some(false), &test.events), Some(false));
        test.ended(Some(NOT_ALLOWED));
        let mut test = Test::running();
        test.recorder.connected(false, test.now, &test.events);
        test.ended(Some(NO_VOICE));
    }

    #[test]
    fn what_the_server_says_of_me_counts() {
        let mut test = Test::running();
        assert!(test.recorder.i_am_heard());
        let suppressed = UserState { session: Some(ME), suppress: Some(true), ..Default::default() };
        test.recorder.user_state(&suppressed, ME, &test.events);
        assert!(!test.recorder.i_am_heard());
        assert_eq!(test.said_about(ME, Some(false)), Some(false));
        test.ended(Some("The server ended the recording."));
    }
}
