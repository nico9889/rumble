//! On Windows the block is memory with a name. This module has the only unsafe code of the feature: a [`Block`] can do nothing but
//! copy what is in it.

use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile};
use windows::core::w;

use crate::game_link::Unavailable;
use crate::game_link::layout::Characters;

const BYTES: usize = Characters::Windows.block_bytes();

pub struct Block {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl Block {
    /// The block with the name that all games know, a new one if there is none.
    fn open() -> windows::core::Result<Self> {
        // SAFETY: the handle says that no file is behind the memory, and the name is a constant that ends with a zero.
        let mapping = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, BYTES as u32, w!("MumbleLink")) }?;
        // SAFETY: the handle was opened just now. The size is asked for, so a block that is too small gives an error.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, BYTES) };
        if view.Value.is_null() {
            let error = windows::core::Error::from_thread();
            // SAFETY: the handle is open, and nobody else has it.
            let _ = unsafe { CloseHandle(mapping) };
            return Err(error);
        }
        Ok(Self { mapping, view })
    }

    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let bytes = self.view.Value.cast::<u8>();
        let length = buffer.len().min(BYTES);
        for (index, byte) in buffer[..length].iter_mut().enumerate() {
            // SAFETY: `open` mapped `BYTES` bytes, which stay until `drop`. The game can write at the same time, so each byte
            // is read once and as volatile, and no reference to the memory is made.
            *byte = unsafe { bytes.add(index).read_volatile() };
        }
        Ok(length)
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: both were opened by `open`, and nobody uses them after this.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
    }
}

pub fn blocks() -> Result<Vec<((), Block)>, Unavailable> {
    let block = Block::open().map_err(|e| Unavailable::System(e.message()))?;
    Ok(vec![((), block)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_can_be_read() {
        let block = Block::open().unwrap();
        let mut buffer = vec![1; BYTES + 1];
        assert_eq!(block.read(&mut buffer).unwrap(), BYTES);
        assert_eq!(buffer[BYTES], 1);
    }
}
