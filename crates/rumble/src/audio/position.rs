//! Where a voice of positional audio is, as seen by the local user, and how it plays from there (STEP 15).
//!
//! Positions are those of Mumble Link: meters, x to the right, y up, z forward, with the left hand.

use std::f32::consts::FRAC_PI_2;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::audio::head::{Filter, Head, HeadProfile};

/// A point or a direction.
pub type Vector = [f32; 3];

/// Nearer than this, a voice has no direction: it would jump from side to side with each step.
pub(super) const SAME_PLACE: f32 = 0.1;

/// The volume that a voice falls toward if it is to be silent in the end: a volume of 0 has no even way down.
const ALMOST_SILENT: f32 = 0.01;

/// The most that the distances can be set to, in meters.
pub const MAX_DISTANCE: f32 = 100.0;

fn dot(a: Vector, b: Vector) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `a` minus `scale` times `b`.
fn minus(a: Vector, scale: f32, b: Vector) -> Vector {
    std::array::from_fn(|i| a[i] - scale * b[i])
}

/// To the right of `front` when `up` is up, with the left hand.
fn cross(up: Vector, front: Vector) -> Vector {
    [
        up[1] * front[2] - up[2] * front[1],
        up[2] * front[0] - up[0] * front[2],
        up[0] * front[1] - up[1] * front[0],
    ]
}

/// `vector` with length 1. `None` if it has no direction, or if it is not made of numbers.
fn unit(vector: Vector) -> Option<Vector> {
    let length = dot(vector, vector).sqrt();
    (length.is_finite() && length > 1e-3).then(|| vector.map(|value| value / length))
}

/// Where the local user hears from, and how they are turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Listener {
    position: Vector,
    right: Vector,
    up: Vector,
    front: Vector,
}

impl Listener {
    /// From what a game says, so any value can come. Directions that mean nothing are taken to be level and forward.
    /// `None` without a usable position.
    pub fn new(position: Vector, front: Vector, top: Vector) -> Option<Self> {
        if !position.iter().all(|value| value.is_finite()) {
            return None;
        }
        let front = unit(front).unwrap_or([0.0, 0.0, 1.0]);
        // Only the part of `top` at a right angle to `front` counts. Without one, any such direction will do.
        let upright = |top: Vector| unit(minus(top, dot(top, front), front));
        let up = unit(top).and_then(upright).or_else(|| upright([0.0, 1.0, 0.0])).or_else(|| upright([0.0, 0.0, 1.0]))?;
        Some(Self { position, right: cross(up, front), up, front })
    }

    /// Where `position` is from here.
    pub fn locate(&self, position: Vector) -> Place {
        let way = minus(position, 1.0, self.position);
        let distance = dot(way, way).sqrt();
        if !distance.is_finite() {
            return Place { distance: f32::MAX, azimuth: 0.0, elevation: 0.0 };
        }
        if distance < SAME_PLACE {
            return Place { distance, azimuth: 0.0, elevation: 0.0 };
        }
        Place {
            distance,
            azimuth: dot(way, self.right).atan2(dot(way, self.front)),
            elevation: (dot(way, self.up) / distance).clamp(-1.0, 1.0).asin(),
        }
    }
}

/// Where a voice is from the listener.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// In meters.
    pub distance: f32,
    /// In radians, clockwise from the front.
    pub azimuth: f32,
    /// In radians, upward.
    pub elevation: f32,
}

/// What the local user listens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ListeningWith {
    /// Each ear gets its own sound, so a voice can come from everywhere.
    #[default]
    Headphones,
    /// Both ears hear both sides: a voice can only be between them.
    Loudspeakers,
}

/// The settings of positional audio.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PositionalOptions {
    pub enabled: bool,
    pub listening_with: ListeningWith,
    pub profile: HeadProfile,
    /// Up to this distance, in meters, a voice has its full volume.
    pub full_volume_up_to: f32,
    /// From this distance on, in meters, it has [`Self::distant_volume`].
    pub quietest_from: f32,
    /// From 0 to 1.
    pub distant_volume: f32,
}

impl Default for PositionalOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            listening_with: ListeningWith::default(),
            profile: HeadProfile::default(),
            full_volume_up_to: 1.0,
            quietest_from: 15.0,
            distant_volume: 0.2,
        }
    }
}

impl PositionalOptions {
    /// How loud a voice is at `distance`. Between the two distances it loses the same share with each meter, as in the
    /// official client.
    fn volume_at(&self, distance: f32) -> f32 {
        // A settings file edited by hand can hold anything.
        let limited = |value: f32, max: f32| if value.is_nan() { 0.0 } else { value.clamp(0.0, max) };
        let near = limited(self.full_volume_up_to, MAX_DISTANCE);
        let far = limited(self.quietest_from, MAX_DISTANCE);
        let distant = limited(self.distant_volume, 1.0);
        if distance <= near {
            1.0
        } else if distance >= far {
            distant
        } else {
            distant.max(ALMOST_SILENT).powf((distance - near) / (far - near))
        }
    }
}

/// How voices with a position play: the settings, and the filters of the chosen profile.
#[derive(Debug, Clone, Copy)]
pub struct Rendering {
    options: PositionalOptions,
    head: &'static Head,
}

impl Default for Rendering {
    fn default() -> Self {
        Self::new(PositionalOptions::default())
    }
}

impl Rendering {
    pub fn new(options: PositionalOptions) -> Self {
        Self { options, head: Head::of(options.profile) }
    }

    /// What turns a voice into one from `place`, for a device with `channels` channels.
    pub fn filter(&self, place: Place, channels: usize) -> Filter {
        let volume = self.options.volume_at(place.distance);
        if channels < 2 {
            return Filter::sides([volume; 2]);
        }
        match self.options.listening_with {
            ListeningWith::Headphones if place.distance < SAME_PLACE => Filter::sides([volume; 2]),
            ListeningWith::Headphones => self.head.filter(place.azimuth, place.elevation, volume),
            ListeningWith::Loudspeakers => {
                // From one side to the other, 0 to 1. The power of both together is always the same, and a voice in the
                // middle is as loud as one without a position.
                let side = (place.azimuth.sin() * place.elevation.cos() + 1.0) / 2.0;
                let (right, left) = (side * FRAC_PI_2).sin_cos();
                Filter::sides([left, right].map(|gain| gain * std::f32::consts::SQRT_2 * volume))
            }
        }
    }
}

/// How the local user hears the positions of others, for one block.
#[derive(Debug, Clone, Copy)]
pub struct Hearing {
    pub listener: Listener,
    pub rendering: Rendering,
    /// How many channels the device has.
    pub channels: usize,
}

impl Hearing {
    pub fn filter(&self, position: Vector) -> Filter {
        self.rendering.filter(self.listener.locate(position), self.channels)
    }
}

/// What a game says about the local user in one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OwnPlace {
    /// Where the player's figure is, which the others hear them from. `None` if it is not to be sent: without a context, the
    /// server would show it to everybody in the channel who has none either.
    pub figure: Option<Vector>,
    pub listener: Option<Listener>,
}

/// The game that is linked, for the server: it brings those together who are in the same one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    /// For the interface.
    pub name: String,
    /// Equal for players who can hear each other's position. Empty if the game does not say who they are.
    pub context: Vec<u8>,
    /// Who the player is in the game.
    pub identity: String,
}

#[derive(Debug, Default)]
struct Shared {
    rendering: Rendering,
    own: Option<OwnPlace>,
    game: Option<Arc<Game>>,
}

/// What the settings and the game say, for the network thread. Clones share it. The locks are only held to copy it.
#[derive(Debug, Clone, Default)]
pub struct PositionalAudio(Arc<Mutex<Shared>>);

impl PositionalAudio {
    fn with<T>(&self, change: impl FnOnce(&mut Shared) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn set_options(&self, options: PositionalOptions) {
        // Loading a profile takes a moment: before the lock.
        let rendering = Rendering::new(options);
        self.with(|shared| {
            shared.rendering = rendering;
            if !options.enabled {
                (shared.own, shared.game) = (None, None);
            }
        });
    }

    pub fn is_enabled(&self) -> bool {
        self.with(|shared| shared.rendering.options.enabled)
    }

    /// Says what the game said last. `None` without one.
    pub fn set_link(&self, link: Option<(OwnPlace, Arc<Game>)>) {
        let (own, game) = link.unzip();
        self.with(|shared| {
            // The game's thread hears a little later that it was turned off.
            if shared.rendering.options.enabled {
                (shared.own, shared.game) = (own, game);
            }
        });
    }

    pub fn game(&self) -> Option<Arc<Game>> {
        self.with(|shared| shared.game.clone())
    }
}

/// A view of a [`PositionalAudio`] for a thread that plays. [`Self::update`] never waits: while the other side writes, it keeps what it
/// had.
#[derive(Debug)]
pub struct Latest {
    shared: PositionalAudio,
    rendering: Rendering,
    own: Option<OwnPlace>,
}

impl Latest {
    pub fn new(shared: PositionalAudio) -> Self {
        let rendering = shared.with(|shared| shared.rendering);
        Self { shared, rendering, own: None }
    }

    pub fn update(&mut self) {
        if let Ok(shared) = self.shared.0.try_lock() {
            (self.rendering, self.own) = (shared.rendering, shared.own);
        }
    }

    pub fn rendering(&self) -> &Rendering {
        &self.rendering
    }

    /// Where the others hear the local user from.
    pub fn figure(&self) -> Option<Vector> {
        self.own?.figure
    }

    /// How to play the voices with a position in the next block. `None` plays them like the others.
    pub fn hearing(&self, channels: usize) -> Option<Hearing> {
        Some(Hearing { listener: self.own?.listener?, rendering: self.rendering, channels })
    }

    pub fn game(&self) -> Option<Arc<Game>> {
        self.shared.game()
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_4, PI};

    use super::*;

    const FRONT: Vector = [0.0, 0.0, 1.0];
    const UP: Vector = [0.0, 1.0, 0.0];

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn directions_follow_the_listener() {
        let level = Listener::new([10.0, 0.0, 10.0], FRONT, UP).unwrap();
        for (at, azimuth, elevation) in [
            ([10.0, 0.0, 12.0], 0.0, 0.0),
            ([12.0, 0.0, 10.0], FRAC_PI_2, 0.0),
            ([10.0, 0.0, 8.0], PI, 0.0),
            ([8.0, 0.0, 10.0], -FRAC_PI_2, 0.0),
            ([10.0, 2.0, 12.0], 0.0, FRAC_PI_4),
            ([10.0, -2.0, 10.0], 0.0, -FRAC_PI_2),
        ] {
            let place = level.locate(at);
            assert!(near(place.azimuth.abs(), azimuth.abs()) && near(place.elevation, elevation), "{at:?}: {place:?}");
            assert!(near(place.azimuth.sin(), azimuth.sin()));
        }
        // Turned to the right, what was in front is on the left. Lying on the back, what was above is in front.
        let turned = Listener::new([0.0; 3], [1.0, 0.0, 0.0], UP).unwrap();
        assert!(near(turned.locate([0.0, 0.0, 5.0]).azimuth, -FRAC_PI_2));
        let lying = Listener::new([0.0; 3], UP, [0.0, 0.0, -1.0]).unwrap();
        assert!(near(lying.locate([0.0, 5.0, 0.0]).elevation, 0.0));
        assert!(near(lying.locate([1.0, 0.0, 0.0]).azimuth, FRAC_PI_2));
    }

    #[test]
    fn whatever_a_game_says_gives_numbers() {
        let odd = [0.0, -0.0, 1.0, -1.0, 1e-30, 1e30, f32::MAX, f32::MIN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        let rendering = Rendering::new(PositionalOptions::default());
        // Every vector of two different odd values, for each argument.
        let vectors: Vec<Vector> = odd.iter().flat_map(|&a| odd.iter().flat_map(move |&b| [[a, b, a], [b, a, a]])).collect();
        for (i, &position) in vectors.iter().enumerate() {
            for (j, &front) in vectors.iter().enumerate().step_by(7) {
                let top = vectors[(i * 31 + j) % vectors.len()];
                let Some(listener) = Listener::new(position, front, top) else {
                    assert!(position.iter().any(|value| !value.is_finite()));
                    continue;
                };
                let place = listener.locate(top);
                assert!(place.distance >= 0.0 && place.azimuth.is_finite() && place.elevation.is_finite(), "{listener:?} {place:?}");
                if j % 5 == 0 {
                    assert!(rendering.filter(place, 2).is_finite());
                }
            }
        }
    }

    #[test]
    fn a_voice_gets_quieter_with_the_distance_only() {
        let options = PositionalOptions::default();
        assert_eq!(options.volume_at(0.0), 1.0);
        assert_eq!(options.volume_at(1.0), 1.0);
        assert!(near(options.volume_at(8.0), 0.2_f32.sqrt()), "halfway");
        assert!(near(options.volume_at(14.999), 0.2));
        assert_eq!(options.volume_at(f32::MAX), 0.2);
        let silent = PositionalOptions { distant_volume: 0.0, ..options };
        assert_eq!(silent.volume_at(15.0), 0.0);
        assert!(silent.volume_at(14.0) < 0.02);
        // The two distances the wrong way round, and nonsense.
        for (near, far, volume) in [(20.0, 5.0, 0.5), (f32::NAN, f32::NAN, f32::NAN), (-1.0, f32::INFINITY, 7.0), (5.0, 5.0, 0.1)] {
            let odd = PositionalOptions { full_volume_up_to: near, quietest_from: far, distant_volume: volume, ..options };
            for distance in [0.0, 1.0, 5.0, 10.0, 25.0, f32::MAX] {
                assert!((0.0..=1.0).contains(&odd.volume_at(distance)), "{near} {far} {volume} at {distance}");
            }
        }
    }

    #[test]
    fn loudspeakers_only_shift_a_voice() {
        let rendering = Rendering::new(PositionalOptions { listening_with: ListeningWith::Loudspeakers, ..PositionalOptions::default() });
        let gains = |azimuth: f32, channels| rendering.filter(Place { distance: 1.0, azimuth, elevation: 0.0 }, channels).sums();
        let [left, right] = gains(0.0, 2);
        assert!(near(left, 1.0) && near(right, 1.0));
        let [left, right] = gains(FRAC_PI_2, 2);
        assert!(near(left, 0.0) && near(right, std::f32::consts::SQRT_2));
        let [left, right] = gains(1.0, 2);
        assert!(near(left * left + right * right, 2.0));
        assert_eq!(gains(1.0, 1), [1.0; 2], "there is one loudspeaker");
    }

    #[test]
    fn the_network_thread_does_not_wait() {
        let shared = PositionalAudio::default();
        let mut latest = Latest::new(shared.clone());
        let own = OwnPlace { figure: Some([1.0; 3]), listener: Listener::new([1.0; 3], FRONT, UP) };
        let game = Arc::new(Game { name: "Game".into(), context: b"Game\0".to_vec(), identity: String::new() });
        shared.set_link(Some((own, game.clone())));
        latest.update();
        assert!(latest.hearing(2).is_none() && latest.figure().is_none(), "it is off");

        shared.set_options(PositionalOptions { enabled: true, ..PositionalOptions::default() });
        shared.set_link(Some((own, game)));
        {
            let _writing = shared.0.lock().unwrap();
            latest.update();
            assert!(latest.hearing(2).is_none());
        }
        latest.update();
        assert!(latest.hearing(2).is_some() && latest.figure().is_some());

        shared.set_options(PositionalOptions::default());
        latest.update();
        assert!(latest.hearing(2).is_none() && latest.figure().is_none() && latest.game().is_none());
    }
}
