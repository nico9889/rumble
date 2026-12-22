#!/usr/bin/env bash
# Copies the settings, identities and accepted certificates of a rumble started without Flatpak to the Flatpak of rumble:
#   move-to-flatpak.sh [--replace]
# --replace: also if the Flatpak has settings already, which are kept beside with the ending ".before-move".
# The old files stay as they are. What is in the system's Keychain is found by both.
set -euo pipefail

app=$HOME/.var/app/me.nico9889.rumble
old_config=${XDG_CONFIG_HOME:-$HOME/.config}/rumble
old_data=${XDG_DATA_HOME:-$HOME/.local/share}/rumble
new_config=$app/config/rumble
new_data=$app/data/rumble

if [ ! -f "$old_config/settings.toml" ]; then
    echo "There are no settings of rumble in $old_config." >&2
    exit 1
fi
if pgrep -x rumble >/dev/null; then
    echo "Close rumble first: it would write its settings again." >&2
    exit 1
fi
for new in "$new_config" "$new_data"; do
    [ -e "$new" ] || continue
    if [ "${1:-}" != --replace ]; then
        echo "The Flatpak has settings already. To put them aside and copy the old ones: $0 --replace" >&2
        exit 1
    fi
    if [ -e "$new.before-move" ]; then
        echo "$new.before-move exists already: move it away first." >&2
        exit 1
    fi
done
for new in "$new_config" "$new_data"; do
    if [ -e "$new" ]; then mv "$new" "$new.before-move"; fi
    mkdir -p "$(dirname "$new")"
done

cp -a "$old_config" "$new_config"
if [ -d "$old_data" ]; then cp -a "$old_data" "$new_data"; fi

# The settings name the files of the identities by their full path.
python3 - "$new_config/settings.toml" "$old_data/" "$new_data/" <<'PY'
import sys
path, old, new = sys.argv[1:]
with open(path, encoding="utf-8") as file:
    text = file.read()
with open(path, "w", encoding="utf-8") as file:
    file.write(text.replace(old, new))
PY
echo "Copied to $app."
