#!/usr/bin/env bash
# Builds the Flatpak of rumble from the last commit (changes that are not committed are left out):
#   scripts/build-flatpak.sh [folder for the result, by default the present one]
# Needs flatpak, flatpak-builder and python3. The first time it downloads about 1.5 GB from Flathub: the base and the compiler.
#
# After a change of Cargo.lock, make the list of the crates again, with flatpak-cargo-generator.py from
# https://github.com/flatpak/flatpak-builder-tools:
#   python3 flatpak-cargo-generator.py Cargo.lock -o packaging/flatpak/cargo-sources.json
set -euo pipefail

out=$(realpath "${1:-.}")
cd "$(dirname "$0")/.."
id=me.nico9889.rumble
build=$PWD/packaging/flatpak/build

if git describe --tags --match 'v*' >/dev/null 2>&1; then
    version=$(python3 scripts/next_version.py)
else
    version=1.0.0-dev # before the first release
fi
if [[ $version == *-dev ]]; then
    # Of several new features only the first changes the version, but GNOME Software must see every build as newer than the last.
    version+=.$(git rev-list --count HEAD)
fi
echo "rumble $version"

mkdir -p "$build"
git archive --format=tar --prefix=rumble/ --add-virtual-file="rumble/version:$version" \
    --add-virtual-file="rumble/timestamp:$(git log -1 --format=%ct)" -o "$build/rumble.tar" HEAD

flatpak --user remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
# Without --disable-cache it would not notice new sources in the archive, and pack the program of the last time.
flatpak-builder --disable-cache --user --install-deps-from=flathub --force-clean --delete-build-dirs --state-dir="$build/state" --repo="$build/repo" \
    "$build/app" "packaging/flatpak/$id.yml"
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo "$build/repo" "$out/rumble-$version.flatpak" "$id" stable
echo "$out/rumble-$version.flatpak"
