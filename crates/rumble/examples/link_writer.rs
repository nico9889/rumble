//! Plays a game that supports Mumble Link, to try positional audio without one: its player stands still or walks in a circle.
//! Linux only.
//!
//! ```bash
//! cargo run --example link_writer -- --context "map 1" --at 3,0,0
//! cargo run --example link_writer -- --context "map 1" --circle 5 --windows
//! ```

#![cfg_attr(not(target_os = "linux"), expect(dead_code, unused_imports, reason = "nothing to do there"))]

use std::error::Error;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::{Duration, Instant};

/// One round of the circle takes this many seconds.
const ROUND_SECONDS: f32 = 12.0;

struct Game {
    name: String,
    context: String,
    identity: String,
    at: [f32; 3],
    circle: f32,
    /// As a Windows game writes it, with two bytes for a character instead of four.
    windows: bool,
    seconds: f32,
}

impl Game {
    fn read(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut game = Self {
            name: "Link writer".into(),
            context: "map 1".into(),
            identity: "Player".into(),
            at: [0.0; 3],
            circle: 0.0,
            windows: false,
            seconds: f32::INFINITY,
        };
        while let Some(argument) = arguments.next() {
            if argument == "--windows" {
                game.windows = true;
                continue;
            }
            let value = arguments.next().ok_or_else(|| format!("{argument} needs a value"))?;
            match argument.as_str() {
                "--name" => game.name = value,
                "--context" => game.context = value,
                "--identity" => game.identity = value,
                "--at" => {
                    let numbers: Vec<f32> = value.split(',').map(str::parse).collect::<Result<_, _>>()?;
                    game.at = numbers.try_into().map_err(|_| "--at needs three numbers: x,y,z")?;
                }
                "--circle" => game.circle = value.parse()?,
                "--seconds" => game.seconds = value.parse()?,
                _ => return Err(format!("unknown: {argument}").into()),
            }
        }
        Ok(game)
    }

    /// The whole block after `seconds`. The player looks forward, along z.
    fn block(&self, tick: u32, seconds: f32) -> Vec<u8> {
        let (x, z) = (seconds / ROUND_SECONDS * std::f32::consts::TAU).sin_cos();
        let [right, up, front] = self.at;
        let place: Vec<u8> = [[right + x * self.circle, up, front + z * self.circle], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]]
            .iter()
            .flatten()
            .flat_map(|value: &f32| value.to_le_bytes())
            .collect();
        let context = &self.context.as_bytes()[..self.context.len().min(255)];
        let mut block = [2_u32.to_le_bytes(), tick.to_le_bytes()].concat();
        block.extend(&place);
        block.extend(self.text(&self.name, 256));
        block.extend(&place);
        block.extend(self.text(&self.identity, 256));
        block.extend((context.len() as u32).to_le_bytes());
        block.extend(context.iter().copied().chain(std::iter::repeat(0)).take(256));
        block.extend(self.text("Plays a game for tests.", 2048));
        block
    }

    fn text(&self, text: &str, characters: usize) -> Vec<u8> {
        let (mut bytes, size): (Vec<u8>, usize) = if self.windows {
            (text.encode_utf16().flat_map(u16::to_le_bytes).collect(), 2)
        } else {
            (text.chars().flat_map(|character| u32::from(character).to_le_bytes()).collect(), 4)
        };
        // The last one marks the end.
        bytes.truncate((characters - 1) * size);
        bytes.resize(characters * size, 0);
        bytes
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Linux only.");
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

    let game = Game::read(std::env::args().skip(1))?;
    let user = std::fs::metadata("/proc/self")?.uid();
    let path = format!("/dev/shm/MumbleLink.{user}");
    let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(&path)?;
    println!("{} writes to {path}. Ctrl+C ends it.", game.name);
    std::io::stdout().flush()?;
    let start = Instant::now();
    for tick in 1.. {
        let seconds = start.elapsed().as_secs_f32();
        if seconds > game.seconds {
            break;
        }
        file.write_all_at(&game.block(tick, seconds), 0)?;
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
