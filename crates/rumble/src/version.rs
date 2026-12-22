//! The version that rumble shows and tells to servers.

/// `RUMBLE_VERSION` of the build, which `scripts/build-flatpak.sh` computes from the commits since the last release tag. A
/// build without it is nobody's release: the number of `Cargo.toml` with "-dev".
pub(crate) const VERSION: &str = match option_env!("RUMBLE_VERSION") {
    Some(version) => version,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};
