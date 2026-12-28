//! Mumble Link (STEP 15): a game writes into a block of shared memory where its player is, and rumble reads it there. Only
//! games that do so by themselves, or with a mod, are heard of; rumble never looks into the memory of other programs.
//!
//! A thread of its own reads while positional audio is on, and waits for nothing else while it is off.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::audio::position::{Game, OwnPlace, PositionalAudio};

mod layout;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod other;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
use other as system;
#[cfg(target_os = "windows")]
use windows as system;

/// How often a linked game is asked. Games write about as often as they draw.
const READ_EVERY: Duration = Duration::from_millis(20);
/// How often a game is looked for.
const SEARCH_EVERY: Duration = Duration::from_secs(1);
/// A game that has not written for so long has ended, or its player is not in a world. As in the official client.
const GONE_AFTER: Duration = Duration::from_secs(5);

/// Why no game can be found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The Flatpak was not given access to shared memory.
    FlatpakPermission,
    /// What the system says about it.
    System(String),
}

impl From<io::Error> for Unavailable {
    fn from(error: io::Error) -> Self {
        Self::System(error.to_string())
    }
}

/// What is known about games, for the interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LinkState {
    #[default]
    Off,
    Unavailable(Unavailable),
    Searching,
    Linked(Arc<Game>),
}

/// The thread that reads. It ends when this is dropped.
pub struct GameLink(mpsc::Sender<bool>);

impl GameLink {
    /// Starts it, still off. What the games say goes to `positional`, and each change of the state to the receiver.
    pub fn spawn(positional: PositionalAudio) -> io::Result<(Self, async_channel::Receiver<LinkState>)> {
        let (switch, switched) = mpsc::channel::<bool>();
        let (states, receiver) = async_channel::unbounded();
        std::thread::Builder::new().name("rumble-game-link".into()).spawn(move || {
            let mut reader = Reader::new(positional, states);
            let mut is_on = false;
            loop {
                let next = if is_on {
                    switched.recv_timeout(reader.step(Instant::now()))
                } else {
                    switched.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                match next {
                    Ok(on) => {
                        if is_on && !on {
                            reader.turn_off();
                        }
                        is_on = on;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        })?;
        Ok((Self(switch), receiver))
    }

    pub fn set_enabled(&self, enabled: bool) {
        // It fails only if the thread panicked.
        let _ = self.0.send(enabled);
    }
}

type Found = Vec<(BlockName, system::Block)>;
#[cfg(target_os = "linux")]
type BlockName = std::path::PathBuf;
#[cfg(not(target_os = "linux"))]
type BlockName = ();

struct Reader {
    positional: PositionalAudio,
    states: async_channel::Sender<LinkState>,
    state: LinkState,
    linked: Option<Linked>,
    /// What each block said when a game was last looked for. A game is there when this changes: an old one leaves its
    /// block behind.
    ticks: HashMap<BlockName, Option<u32>>,
    /// The blocks where nobody writes, open until the next search. On Windows a block is there only while somebody has it open, and
    /// a game may look for it only once, when it starts.
    kept: Found,
    buffer: Vec<u8>,
}

struct Linked {
    block: system::Block,
    tick: Option<u32>,
    changed_at: Instant,
    /// The parts of the block that say which game it is.
    said: [Vec<u8>; 2],
    game: Arc<Game>,
}

impl Reader {
    fn new(positional: PositionalAudio, states: async_channel::Sender<LinkState>) -> Self {
        let buffer = vec![0; layout::Characters::Unix.block_bytes()];
        Self { positional, states, state: LinkState::Off, linked: None, ticks: HashMap::new(), kept: Found::new(), buffer }
    }

    fn turn_off(&mut self) {
        self.linked = None;
        self.ticks.clear();
        self.kept.clear();
        self.positional.set_link(None);
        self.tell(LinkState::Off);
    }

    fn tell(&mut self, state: LinkState) {
        if self.state != state {
            self.state = state.clone();
            // It fails only while rumble ends.
            let _ = self.states.try_send(state);
        }
    }

    /// Reads the linked game, or looks for one. Returns when to do it again.
    fn step(&mut self, now: Instant) -> Duration {
        self.step_with(now, system::blocks)
    }

    fn step_with(&mut self, now: Instant, blocks: impl FnOnce() -> Result<Found, Unavailable>) -> Duration {
        // Open until the search is done, see `kept`.
        let mut _ended = None;
        if self.linked.is_some() {
            if self.follow(now) {
                return READ_EVERY;
            }
            _ended = self.linked.take();
            // What the block says now is old.
            self.ticks.clear();
            self.positional.set_link(None);
            self.tell(LinkState::Searching);
        }
        match blocks() {
            Ok(blocks) => {
                if self.link_one(blocks, now) {
                    return READ_EVERY;
                }
                self.tell(LinkState::Searching);
            }
            Err(unavailable) => self.tell(LinkState::Unavailable(unavailable)),
        }
        SEARCH_EVERY
    }

    /// Links the first of `blocks` that somebody writes to.
    fn link_one(&mut self, blocks: Found, now: Instant) -> bool {
        self.ticks.retain(|name, _| blocks.iter().any(|(there, _)| there == name));
        self.kept = blocks;
        for index in 0..self.kept.len() {
            let (name, block) = &self.kept[index];
            let Ok(length) = block.read(&mut self.buffer) else { continue };
            let tick = layout::tick(&self.buffer[..length]);
            // Only a second look can tell whether it changes.
            let before = self.ticks.insert(name.clone(), tick);
            if tick.is_none() || before.is_none_or(|before| before == tick) {
                continue;
            }
            let game = Arc::new(layout::game(&self.buffer[..length]));
            let (_, block) = self.kept.swap_remove(index);
            self.linked = Some(Linked { block, tick, changed_at: now, said: layout::about_game(&self.buffer[..length]).map(<[u8]>::to_vec), game });
            return self.follow(now);
        }
        false
    }

    /// Passes on what the linked game says now. `false` if it does not say anything anymore.
    fn follow(&mut self, now: Instant) -> bool {
        let Some(linked) = &mut self.linked else { return false };
        let Ok(length) = linked.block.read(&mut self.buffer) else { return false };
        let block = &self.buffer[..length];
        let Some(tick) = layout::tick(block) else { return false };
        if linked.tick != Some(tick) {
            (linked.tick, linked.changed_at) = (Some(tick), now);
        } else if now.saturating_duration_since(linked.changed_at) > GONE_AFTER {
            return false;
        }
        let about_game = layout::about_game(block);
        if linked.said != about_game {
            linked.said = about_game.map(<[u8]>::to_vec);
            let game = layout::game(block);
            if *linked.game != game {
                linked.game = Arc::new(game);
            }
        }
        let Some(own) = layout::own_place(block) else { return false };
        // The server takes players without a context for players of the same game.
        let figure = own.figure.filter(|_| !linked.game.context.is_empty());
        let game = linked.game.clone();
        self.positional.set_link(Some((OwnPlace { figure, ..own }, game.clone())));
        self.tell(LinkState::Linked(game));
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::layout::Characters;
    use super::layout::tests::block;
    use super::*;
    use crate::audio::position::{Latest, PositionalOptions};

    /// A game that writes into a file, and rumble's reader of it.
    struct Rig {
        folder: std::path::PathBuf,
        reader: Reader,
        states: async_channel::Receiver<LinkState>,
        positional: PositionalAudio,
        now: Instant,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("rumble-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let positional = PositionalAudio::default();
            positional.set_options(PositionalOptions { enabled: true, ..PositionalOptions::default() });
            let (sender, states) = async_channel::unbounded();
            Self { folder, reader: Reader::new(positional.clone(), sender), states, positional, now: Instant::now() }
        }

        fn write(&self, tick: u32, x: f32, context: &[u8]) {
            std::fs::write(self.folder.join("block"), block(Characters::Windows, tick, [x, 0.0, 0.0], "Game", context)).unwrap();
        }

        /// Lets the reader go on after `wait`, and returns the state it told, if any.
        fn step(&mut self, wait: Duration) -> Option<LinkState> {
            self.now += wait;
            let path = self.folder.join("block");
            self.reader.step_with(self.now, || Ok(linux::open_for_test(&path).map(|block| (path, block)).into_iter().collect()));
            self.states.try_recv().ok()
        }

        fn figure(&self) -> Option<f32> {
            let mut latest = Latest::new(self.positional.clone());
            latest.update();
            latest.figure().map(|[x, ..]| x)
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn a_game_comes_goes_and_comes_back() {
        let mut rig = Rig::new("game");
        assert_eq!(rig.step(SEARCH_EVERY), Some(LinkState::Searching));
        rig.write(5, 1.0, b"map");
        assert_eq!(rig.step(SEARCH_EVERY), None, "it could be an old one");
        assert_eq!(rig.step(SEARCH_EVERY), None, "it does not change");
        rig.write(6, 2.0, b"map");
        let Some(LinkState::Linked(game)) = rig.step(SEARCH_EVERY) else { panic!("not linked") };
        assert_eq!((game.name.as_str(), game.context.as_slice(), rig.figure()), ("Game", b"Game\0map".as_slice(), Some(2.0)));

        rig.write(7, 3.0, b"map");
        assert_eq!((rig.step(READ_EVERY), rig.figure()), (None, Some(3.0)));
        rig.write(8, 4.0, b"");
        assert!(matches!(rig.step(READ_EVERY), Some(LinkState::Linked(game)) if game.context.is_empty()));
        assert_eq!(rig.figure(), None, "nobody could say who may know");
        rig.write(9, 5.0, b"map");
        rig.step(READ_EVERY);

        assert_eq!((rig.step(GONE_AFTER), rig.figure()), (None, Some(5.0)), "a pause");
        assert_eq!((rig.step(READ_EVERY), rig.figure()), (Some(LinkState::Searching), None));
        assert_eq!((rig.step(SEARCH_EVERY), rig.figure()), (None, None), "its block is still there");
        rig.write(1, 6.0, b"map");
        assert!(matches!(rig.step(SEARCH_EVERY), Some(LinkState::Linked(_))));
        rig.reader.turn_off();
        assert_eq!((rig.states.try_recv().ok(), rig.figure()), (Some(LinkState::Off), None));
    }

    #[test]
    fn the_thread_follows_the_switch() {
        let (link, states) = GameLink::spawn(PositionalAudio::default()).unwrap();
        link.set_enabled(true);
        assert_ne!(states.recv_blocking(), Ok(LinkState::Off));
        link.set_enabled(false);
        while states.recv_blocking() != Ok(LinkState::Off) {}
        drop(link);
        assert!(states.recv_blocking().is_err(), "it ended");
    }
}
