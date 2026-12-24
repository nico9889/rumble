#!/bin/sh
# See ../../../2026-12_audio_capture_review.md. Rebuilds the test data and runs everything. usage: fetch.sh DATA_DIR   (needs a venv with numpy and scipy in DATA_DIR/venv)
# ESC-50 is CC BY-NC 3.0, MS-SNSD is on GitHub under MIT (speech: see its clean_test/Readme.md), DeepFilterNet asset: MIT/Apache.
# The recordings are for measuring only: do not commit them.
set -eu
D=$1; P=$(cd "$(dirname "$0")/.." && pwd); mkdir -p "$D/esc50/wav" "$D/esc50/knock" "$D/snsd/wav" "$D/dfn/wav" "$D/streams" "$D/traces"
E5=https://raw.githubusercontent.com/karolpiczak/ESC-50/master; SN=https://raw.githubusercontent.com/microsoft/MS-SNSD/master
curl -sSf -o "$D/esc50/meta.csv" $E5/meta/esc50.csv
grep -E 'mouse_click|keyboard_typing' "$D/esc50/meta.csv" | cut -d, -f1 | xargs -P6 -I{} curl -sSf -o "$D/esc50/wav/{}" $E5/audio/{}
grep door_wood_knock "$D/esc50/meta.csv" | cut -d, -f1 | xargs -P6 -I{} curl -sSf -o "$D/esc50/knock/{}" $E5/audio/{}
[ -d "$D/snsd/repo" ] || git clone -q --depth 1 --filter=blob:none --no-checkout https://github.com/microsoft/MS-SNSD "$D/snsd/repo"
git -C "$D/snsd/repo" ls-tree -r --name-only HEAD > "$D/snsd/names.txt"
{ grep -E 'noise_(test|train)/(Typing|AirConditioner_[1-4])' "$D/snsd/names.txt"; grep 'clean_test/.*wav' "$D/snsd/names.txt" | awk 'NR%22==0'; } |
  while read -r f; do curl -sSf -o "$D/snsd/wav/$(echo "$f" | tr / _)" "$SN/$f"; done
curl -sSf -o "$D/dfn/wav/clean_freesound_33711.wav" https://raw.githubusercontent.com/Rikorose/DeepFilterNet/main/assets/clean_freesound_33711.wav
PY="$D/venv/bin/python -I"; B="$P/target/debug/audio-probe"
$PY "$P/scripts/gen.py" "$D" "$D/streams"; $PY "$P/scripts/gen2.py" "$D" "$D/streams"
(cd "$P" && CARGO_BUILD_JOBS=2 cargo build)
for f in "$D"/streams/*.raw; do "$B" trace "$f" "$D/traces/$(basename "$f" .raw).f32"; done   # about 15 minutes
$PY "$P/scripts/analyse.py" "$D"; $PY "$P/scripts/compare.py" "$D"
for s in gain extra pump; do $PY "$P/scripts/$s.py" "$D" "$B"; done
