# STEP 10.1: a Flatpak for Linux

The first part of STEP 10, planned in `WP-R17-flatpak.md`. Built and tried on 2026-12-22.
The owner tried it on Fedora and released it as 1.0.0 the same day.

## What there is now

- `scripts/build-flatpak.sh` makes `rumble-<version>.flatpak` (16 MB) from the last commit.
- `packaging/flatpak/`: the recipe and the list of the crates. `packaging/linux/`: menu entry, description, icon.
- The icon is a headset around a lightning bolt, for voice and for the name, in flat colours. The owner chose it on 2026-12-22.
- Every window carries `me.nico9889.rumble`, by which a desktop finds its name and icon.
- `scripts/move-to-flatpak.sh` copies settings, identities and accepted certificates of an installation without Flatpak.
- The version starts at 1.0.0 and is computed from the commits since the last tag by `scripts/next_version.py`. Builds that are not a
  release end with "-dev". It is also what servers are told.
- Since 2027-01-01 every delivery of packages is a release with its tag `v<version>` on `main`, `v1.1.39` being the first after `v1.0.0`. Before, several
  new features in a row kept the same version, since only the first one since the last tag changes it.

## How

- The crates are listed in `cargo-sources.json`, to be made again after each change of `Cargo.lock`. `mumble-proto` reads the protocol
  files from outside its own folder, so the recipe copies them by hand.
- `version.rs` takes `RUMBLE_VERSION` from the build.
- `scripts/add_release.py` writes the version into the metainfo of each build. Up to 1.1.5-dev every build told the desktop that it was 1.0.0.

## Found on the way

- **GNOME Software never updates from a file** (sources of version 49 and `main`, `gs_plugin_flatpak_file_to_app_bundle`): if the program is
  installed, it shows the installed one and does not read the version in the file. `flatpak install --user <file>` updates it, tried here.
  Updates in GNOME Software need a repository, the second option of D-1 in `WP-R17-flatpak.md`.
- `flatpak-builder` does not notice new sources in a local archive and packs its earlier build. The script turns its cache off.
- "Copy image" closed the clipboard at once: the image was lost wherever no clipboard manager took it over. Now it stays while rumble runs.
- A file dropped on the window cannot be read in the sandbox, since gpui does not use the portal for it. The message says to
  use the Image button.
- Notifications need `xdg-dbus-proxy` 0.1.6 (August 2024) or newer on the system. With 0.1.5, as on Ubuntu 24.04, none is shown:
  `zbus` 6, used by gpui, no longer has the exception for older ones.
- GNOME Software shows no licence and no links for a `.flatpak` file, though the file has them: for files it loads the AppStream data
  without those fields (`gs_flatpak_file_to_app_bundle`). It says "potentially unsafe" also because of the X11 permission, which copying
  an image needs on Wayland: gpui 0.3.0 offers only text there.

## Checks

- 1017 tests; clippy with only the known `enum_variant_names`; `desktop-file-validate`, `appstreamcli validate`.
- In the sandbox, with the official server 1.5.517: a call between two Flatpaks, a tone without gaps over UDP; an identity moved to
  GNOME Keyring; an identity exported and an image chosen through the system's dialogs; an image copied and
  pasted; a notification and its click.
- On Fedora, by the owner: approved for the release. GNOME Software shows the licence and the site once it is installed.

## Licenses in the package (2026-12-26)

`/app/share/licenses/me.nico9889.rumble` has the license of rumble, that of Mumble (parts of the code are ported from it) and
`THIRD-PARTY-LICENSES.txt`: the 725 libraries in the program, each with the address of its source, and their license texts, C libraries such as Opus
included. `scripts/third_party_licenses.py` writes it during the build and stops the build when a library has no license text. For crates that name
a license without its text, the standard text is in `packaging/licenses/`. The Windows and macOS packages can use the same script.
