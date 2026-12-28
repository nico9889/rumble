//! macOS: not built and tried yet.

use std::convert::Infallible;
use std::io;

use crate::game_link::Unavailable;

pub struct Block(Infallible);

impl Block {
    pub fn read(&self, _buffer: &mut [u8]) -> io::Result<usize> {
        match self.0 {}
    }
}

pub fn blocks() -> Result<Vec<((), Block)>, Unavailable> {
    Err(Unavailable::System("Not available on this system.".into()))
}
