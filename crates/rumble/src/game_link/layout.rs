//! The block of memory of Mumble Link, from bytes to what a game says. A game, or whoever else wrote it, can have put
//! anything there.

use crate::audio::position::{Game, Listener, OwnPlace, Vector};

/// How many bytes one character takes, which depends on the system of the game. Windows games on Linux have
/// [`Self::Windows`] too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Characters {
    Windows = 2,
    Unix = 4,
}

const POSITIONS: usize = 8;
const VECTORS: usize = 3;
const VECTOR_BYTES: usize = 12;
const NAME: usize = POSITIONS + VECTORS * VECTOR_BYTES;
const NAME_CHARACTERS: usize = 256;
const DESCRIPTION_CHARACTERS: usize = 2048;
const CONTEXT_BYTES: usize = 256;

impl Characters {
    /// The size of the whole block.
    pub const fn block_bytes(self) -> usize {
        self.context() + CONTEXT_BYTES + DESCRIPTION_CHARACTERS * self as usize
    }

    const fn camera(self) -> usize {
        NAME + NAME_CHARACTERS * self as usize
    }

    const fn identity(self) -> usize {
        self.camera() + VECTORS * VECTOR_BYTES
    }

    const fn context_length(self) -> usize {
        self.identity() + NAME_CHARACTERS * self as usize
    }

    const fn context(self) -> usize {
        self.context_length() + 4
    }

    /// Which ones `block` has. The first two characters of a name, read as one, are none that exists.
    fn of(block: &[u8]) -> Self {
        let first = number(block, NAME).unwrap_or(0);
        if block.len() < Self::Unix.context() + CONTEXT_BYTES || char::from_u32(first).is_none() { Self::Windows } else { Self::Unix }
    }

    /// The text at `start`, up to its end mark.
    fn text(self, block: &[u8], start: usize) -> String {
        let bytes = block.get(start..start + NAME_CHARACTERS * self as usize).unwrap_or_default();
        match self {
            Self::Windows => {
                let units = bytes.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).take_while(|unit| *unit != 0);
                char::decode_utf16(units).map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
            }
            Self::Unix => {
                let units = bytes.as_chunks::<4>().0.iter().map(|unit| u32::from_le_bytes(*unit)).take_while(|unit| *unit != 0);
                units.map(|unit| char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
            }
        }
    }
}

fn number(block: &[u8], start: usize) -> Option<u32> {
    block.get(start..)?.first_chunk().copied().map(u32::from_le_bytes)
}

/// Position, front and top at `start`.
fn vectors(block: &[u8], start: usize) -> Option<[Vector; VECTORS]> {
    let values = block.get(start..start + VECTORS * VECTOR_BYTES)?.as_chunks::<4>().0;
    Some(std::array::from_fn(|vector| std::array::from_fn(|axis| f32::from_le_bytes(values[vector * 3 + axis]))))
}

/// The number that a game changes each time it writes. `None` if nobody writes in this way.
pub fn tick(block: &[u8]) -> Option<u32> {
    number(block, 0).filter(|version| (1..=2).contains(version))?;
    number(block, 4)
}

/// Where the local user is.
pub fn own_place(block: &[u8]) -> Option<OwnPlace> {
    let figure = vectors(block, POSITIONS)?;
    // In the first version nobody spoke of a camera.
    let [position, front, top] = if number(block, 0) == Some(1) { figure } else { vectors(block, Characters::of(block).camera())? };
    let [figure, ..] = figure;
    // Exactly (0, 0, 0) means none in the voice packets.
    let figure = if figure == [0.0; 3] { [0.0, 0.0, f32::MIN_POSITIVE] } else { figure };
    let figure = Some(figure).filter(|figure| figure.iter().all(|value| value.is_finite()));
    Some(OwnPlace { figure, listener: Listener::new(position, front, top) })
}

/// The parts of a block that say which game it is: without the places, which change all the time.
pub fn about_game(block: &[u8]) -> [&[u8]; 2] {
    let characters = Characters::of(block);
    let name = block.get(NAME..characters.camera()).unwrap_or_default();
    let identity_and_context = block.get(characters.identity()..characters.context() + CONTEXT_BYTES).unwrap_or_default();
    [name, identity_and_context]
}

/// Which game it is, and whom the local user plays with.
pub fn game(block: &[u8]) -> Game {
    let characters = Characters::of(block);
    let name = characters.text(block, NAME);
    if number(block, 0) == Some(1) {
        return Game { name, context: Vec::new(), identity: String::new() };
    }
    // One less than there is room for, as in the official client.
    let length = number(block, characters.context_length()).unwrap_or(0).min(CONTEXT_BYTES as u32 - 1) as usize;
    let context = block.get(characters.context()..characters.context() + length).unwrap_or_default();
    Game { context: context_for_server(&name, context), identity: characters.text(block, characters.identity()), name }
}

/// The bytes that the official client sends for a game's context. The server compares them one by one, so rumble's have to
/// be the same: the name, a zero and the context, but only up to the first zero in it, with what is not text replaced,
/// and cut to as many bytes as the whole has UTF-16 units.
fn context_for_server(name: &str, context: &[u8]) -> Vec<u8> {
    let context = text_as_qt(context.split(|byte| *byte == 0).next().unwrap_or_default());
    if context.is_empty() {
        return Vec::new();
    }
    let whole = format!("{name}\0{context}");
    let length = whole.encode_utf16().count();
    let mut bytes = whole.into_bytes();
    bytes.truncate(length);
    bytes
}

/// UTF-8 as Qt reads it: without a byte order mark, and with a replacement for each byte that does not fit, where the
/// standard library has one for each sequence.
fn text_as_qt(bytes: &[u8]) -> String {
    let mut rest = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut text = String::new();
    while let Err(e) = std::str::from_utf8(rest) {
        let (valid, invalid) = rest.split_at(e.valid_up_to());
        text.push_str(&String::from_utf8_lossy(valid));
        text.push(char::REPLACEMENT_CHARACTER);
        rest = &invalid[1..];
    }
    text.push_str(&String::from_utf8_lossy(rest));
    text
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A block as a game writes it, with the figure at `position`, looking to the right, and the camera 3 m behind it.
    pub(in crate::game_link) fn block(characters: Characters, tick: u32, position: Vector, name: &str, context: &[u8]) -> Vec<u8> {
        let mut block = vec![0; characters.block_bytes()];
        let mut put = |start: usize, bytes: &[u8]| block[start..start + bytes.len()].copy_from_slice(bytes);
        let vectors = |position: Vector| -> Vec<u8> {
            [position, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]].iter().flatten().flat_map(|value: &f32| value.to_le_bytes()).collect()
        };
        let text = |text: &str| -> Vec<u8> {
            match characters {
                Characters::Windows => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                Characters::Unix => text.chars().flat_map(|character| u32::from(character).to_le_bytes()).collect(),
            }
        };
        put(0, &2_u32.to_le_bytes());
        put(4, &tick.to_le_bytes());
        put(POSITIONS, &vectors(position));
        put(NAME, &text(name));
        put(characters.camera(), &vectors([position[0] - 3.0, position[1], position[2]]));
        put(characters.identity(), &text("Zoë"));
        put(characters.context_length(), &u32::try_from(context.len()).unwrap().to_le_bytes());
        put(characters.context(), context);
        block
    }

    #[test]
    fn both_layouts_say_the_same() {
        assert_eq!((Characters::Windows.block_bytes(), Characters::Unix.block_bytes()), (5460, 10580));
        for characters in [Characters::Windows, Characters::Unix] {
            let mut block = block(characters, 7, [1.0, 2.0, 3.0], "Gämé", b"map 1");
            // A block that was made for the larger layout can hold the smaller one.
            for size in [block.len(), Characters::Unix.block_bytes()] {
                block.resize(size, 0);
                assert_eq!(tick(&block), Some(7));
                assert_eq!(game(&block), Game { name: "Gämé".into(), context: b"G\xc3\xa4m\xc3\xa9\0map".to_vec(), identity: "Zoë".into() });
                let own = own_place(&block).unwrap();
                assert_eq!(own.figure, Some([1.0, 2.0, 3.0]));
                assert_eq!(own.listener, Listener::new([-2.0, 2.0, 3.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
            }
        }
    }

    #[test]
    fn the_first_version_has_neither_camera_nor_context() {
        let mut block = block(Characters::Unix, 7, [0.0; 3], "Game", b"map 1");
        block[0] = 1;
        assert_eq!(game(&block), Game { name: "Game".into(), context: Vec::new(), identity: String::new() });
        let own = own_place(&block).unwrap();
        assert_eq!(own.listener, Listener::new([0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
        assert_eq!(own.figure, Some([0.0, 0.0, f32::MIN_POSITIVE]), "not exactly zero, which means none");
    }

    #[test]
    fn a_block_of_any_length_and_content_is_harmless() {
        let whole = block(Characters::Unix, 7, [f32::NAN, 0.0, 0.0], "Game", b"map 1");
        assert_eq!(own_place(&whole).map(|own| own.figure), Some(None));
        let mut noise = 1_u32;
        for length in (0..whole.len()).step_by(13).chain(0..60) {
            let mut bytes: Vec<u8> = whole[..length].to_vec();
            for _ in 0..2 {
                let _ = (tick(&bytes), own_place(&bytes), game(&bytes));
                for byte in bytes.iter_mut().skip(4) {
                    noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    *byte = (noise >> 16) as u8;
                }
            }
        }
        assert_eq!(tick(&[]), None);
        assert_eq!(tick(&[3, 0, 0, 0, 1, 0, 0, 0]), None, "an unknown version");
    }

    /// `link_contexts.txt` was written by a small program with Qt 5.15 that goes the official client's way: for each game, its
    /// name, its context and the bytes that the server gets.
    #[test]
    fn the_server_gets_the_same_context_as_from_the_official_client() {
        let bytes = |hex: &str| -> Vec<u8> { hex.as_bytes().as_chunks::<2>().0.iter().map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect() };
        let mut cases = 0;
        for line in include_str!("link_contexts.txt").lines() {
            let [name, context, sent] = line.split(' ').map(bytes).collect::<Vec<_>>().try_into().unwrap();
            assert_eq!(context_for_server(std::str::from_utf8(&name).unwrap(), &context), sent, "{line}");
            cases += 1;
        }
        assert!(cases > 100, "{cases}");
    }
}
