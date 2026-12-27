#!/usr/bin/env bash
# Builds rumble for Windows (x86_64) on Linux and packs it, with the licenses, into a zip. Run on request only:
#   scripts/build-windows.sh [folder for the result, by default the present one]
# Needs rustup, python3, curl, unzip, zip, MinGW-w64 with C++ and POSIX threads, and Wine. On Ubuntu:
#   apt install gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64 wine64 curl unzip zip python3
# It builds the files as they are now, also changes that are not committed. The version comes from the last commit.
#
# The shaders of gpui need Microsoft's compiler. gpui runs fxc.exe for that, which only Windows has. Here the same compiler
# comes as a DLL from Microsoft's .NET package on nuget.org (40 MB, downloaded once) and runs under Wine. It is only a tool
# of the build and not part of the zip.
#
# The program is not signed. It writes its log to the terminal it was started from, if any.
set -euo pipefail

out=$(realpath "${1:-.}")
cd "$(dirname "$0")/.."
target=x86_64-pc-windows-gnu
build=$PWD/target/windows
package=microsoft.windowsdesktop.app.runtime.win-x64
package_version=11.0.1
dll=D3DCompiler_47_cor3.dll
dll_sha256=3e56c1a0867aa04cbca948b3664fcac5d51275865cd044a45a3fd6ce636ee914

# Debian and Ubuntu have two variants of MinGW-w64, and the default one lacks the threads of C++. Others have one, without a suffix.
compiler() {
    command -v "x86_64-w64-mingw32-$1-posix" || command -v "x86_64-w64-mingw32-$1" || { echo "MinGW-w64 is missing: $1" >&2; return 1; }
}
cc=$(compiler gcc)
cxx=$(compiler g++)
command -v x86_64-w64-mingw32-windres >/dev/null || { echo "MinGW-w64 is missing: windres" >&2; exit 1; }
# The script "wine" of Debian and Ubuntu asks for the 32-bit part, which is not needed.
wine=$(PATH=/usr/lib/wine:$PATH command -v wine64 || command -v wine) || { echo "Wine is missing" >&2; exit 1; }

version=$(python3 scripts/next_version.py)
echo "rumble $version"
if ! git diff --quiet HEAD; then
    echo "warning: with changes that are not committed" >&2
fi

rustup target add "$target"
cargo fetch --locked --target "$target"

# The shaders.
mkdir -p "$build/shaders"
if ! echo "$dll_sha256  $build/$dll" | sha256sum --check --status 2>/dev/null; then
    curl --fail --location --silent --show-error -o "$build/package.zip" \
        "https://api.nuget.org/v3-flatcontainer/$package/$package_version/$package.$package_version.nupkg"
    unzip -qoj "$build/package.zip" "*/$dll" -d "$build"
    rm "$build/package.zip"
    echo "$dll_sha256  $build/$dll" | sha256sum --check --quiet
fi
cargo metadata --offline --locked --format-version 1 --filter-platform "$target" | python3 -c '
import json, pathlib, sys
crate, = (p for p in json.load(sys.stdin)["packages"] if p["name"] == "gpui_renderer_d3d11")
sys.stdout.buffer.write((pathlib.Path(crate["manifest_path"]).parent / "src/shaders.hlsl").read_bytes())
' >"$build/shaders.hlsl"
"$cc" -O2 -Wall -static -o "$build/compile_shaders.exe" packaging/windows/compile_shaders.c
rm -f "$build"/shaders/*.cso
# An environment of its own: Wine takes over all the variables, and some of them can make it crash.
(cd "$build" && env -i HOME="$build" PATH="$PATH" WINEPREFIX="$build/wine" WINEDEBUG=-all WINEDLLOVERRIDES="mscoree,mshtml=" \
    "$wine" compile_shaders.exe "$dll" shaders.hlsl shaders)

# Windows and gpui take the resource with the number 1 as the icon.
echo '1 ICON "packaging/windows/rumble.ico"' | x86_64-w64-mingw32-windres --output-format=coff --output="$build/icon.o"

export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$cc CC_x86_64_pc_windows_gnu=$cc CXX_x86_64_pc_windows_gnu=$cxx
GPUI_SHADERS_DIR=$build/shaders RUMBLE_VERSION=$version CARGO_PROFILE_RELEASE_STRIP=symbols \
    cargo rustc --locked --release --target "$target" --target-dir "$PWD/target" -p rumble --bin rumble -- -C "link-arg=$build/icon.o"

name=rumble-$version-windows-x64
rm -rf "${build:?}/$name" "$out/$name.zip"
mkdir "$build/$name"
python3 scripts/third_party_licenses.py "$target" "$build/$name/THIRD-PARTY-LICENSES.txt"
cp "target/$target/release/rumble.exe" LICENSE LICENSE-BSD-Mumble "$build/$name"
(cd "$build" && zip -qr "$out/$name.zip" "$name")
echo "$out/$name.zip"
