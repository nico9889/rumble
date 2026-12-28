//! On Linux the block is a file in memory, which every program can open by its name.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::game_link::Unavailable;
use crate::game_link::layout::Characters;

const SHARED_MEMORY: &str = "/dev/shm";

/// The permissions that the sandbox of a Flatpak was started with. Does not exist outside of one.
const FLATPAK_INFO: &str = "/.flatpak-info";

pub struct Block(File);

impl Block {
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(buffer, 0)
    }
}

/// The blocks that a game could be writing to, by name.
pub fn blocks() -> Result<Vec<(PathBuf, Block)>, Unavailable> {
    if fs::read_to_string(FLATPAK_INFO).is_ok_and(|info| !has_shared_memory(&info)) {
        return Err(Unavailable::FlatpakPermission);
    }
    // The owner of the folder about this process is the user it runs as.
    let user = fs::metadata("/proc/self").map_err(Unavailable::from)?.uid();
    blocks_in(Path::new(SHARED_MEMORY), user)
}

/// Whether the Flatpak sees the system's shared memory instead of one of its own.
fn has_shared_memory(info: &str) -> bool {
    info.lines().filter_map(|line| line.strip_prefix("devices=")).any(|devices| devices.split(';').any(|device| device == "shm"))
}

fn blocks_in(folder: &Path, user: u32) -> Result<Vec<(PathBuf, Block)>, Unavailable> {
    let name = format!("MumbleLink.{user}");
    let own = folder.join(&name);
    // Many games only look for a block and never make one.
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&own) {
        Ok(file) => file.set_len(Characters::Unix.block_bytes() as u64)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    // Steam as a Flatpak gives its games a folder of their own.
    let of_flatpaks = fs::read_dir(folder)?
        .flatten()
        .filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b"flatpak-"))
        .map(|entry| entry.path().join(&name));
    Ok(std::iter::once(own).chain(of_flatpaks).filter_map(|path| Some((path.clone(), open(&path, user)?))).collect())
}

/// Everybody can write in the folder. So only an ordinary file of the same user counts, and no link to one; what else has
/// the name could make rumble wait, or read what is not meant for it.
fn open(path: &Path, user: u32) -> Option<Block> {
    let is_expected = |found: &fs::Metadata| found.is_file() && found.uid() == user;
    let named = fs::symlink_metadata(path).ok().filter(is_expected)?;
    let file = File::open(path).ok()?;
    let opened = file.metadata().ok().filter(is_expected)?;
    ((opened.dev(), opened.ino()) == (named.dev(), named.ino())).then_some(Block(file))
}

/// The block at `path`, whoever made it.
#[cfg(test)]
pub(super) fn open_for_test(path: &Path) -> Option<Block> {
    File::open(path).ok().map(Block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_of_the_user_is_read() {
        let folder = std::env::temp_dir().join(format!("rumble-link-{}", std::process::id()));
        let of_steam = folder.join("flatpak-com.valvesoftware.Steam-1");
        fs::create_dir_all(&of_steam).unwrap();
        let user = fs::metadata(&folder).unwrap().uid();
        let name = format!("MumbleLink.{user}");
        let names = || blocks_in(&folder, user).unwrap().into_iter().map(|(path, _)| path).collect::<Vec<_>>();

        assert_eq!(names(), [folder.join(&name)], "made for the game");
        assert_eq!(fs::metadata(folder.join(&name)).unwrap().len(), 10580);
        fs::write(of_steam.join(&name), "block").unwrap();
        assert_eq!(names(), [folder.join(&name), of_steam.join(&name)]);

        fs::remove_file(folder.join(&name)).unwrap();
        std::os::unix::fs::symlink(of_steam.join(&name), folder.join(&name)).unwrap();
        assert_eq!(names(), [of_steam.join(&name)], "a link is not followed");
        assert!(open(&of_steam.join(&name), user + 1).is_none(), "of somebody else");
        assert!(open(&of_steam, user).is_none(), "a folder");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_flatpak_needs_the_permission() {
        assert!(!has_shared_memory("[Context]\nshared=network;ipc;\ndevices=dri;\n"));
        assert!(!has_shared_memory("[Context]\ndevices=all;\n"), "all devices, but not the shared memory");
        assert!(has_shared_memory("[Context]\ndevices=dri;shm;\n"));
        assert!(has_shared_memory("[Context]\ndevices=shm;\n"));
    }
}
