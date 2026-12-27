#!/bin/bash
# Writes openiv.txt: what OpenIV makes of the clips. By hand, when macOS or its
# speech model has changed (tests/apple.rs says so) or OpenIV has.
#
#   tests/data/openiv.sh /path/to/openiv/target/release/openiv
#
# It plays files to `interview-check`, without cards and without Claude: no
# microphone, no permission, no network, and none of the person's own settings.
set -euo pipefail
app="$1"
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap '/usr/bin/trash "$work"' EXIT
export REC_SETTINGS="$work/none/settings.json"
while IFS='|' read -r name voice lang text; do
  case "$name" in '#'*|'') continue ;; esac
  say -v "$voice" -o "$work/$name.wav" --data-format=LEF32@48000 "$text" < /dev/null
  "$app" interview-check "$work/$name.wav" --locale "$lang" < /dev/null > "$work/$name.txt"
done < "$here/clips.txt"
{
  echo "# By openiv.sh: when each line starts, in seconds, and what it says."
  echo "openiv $("$app" --version | cut -d' ' -f2)"
  echo "macos $(sw_vers -buildVersion)"
  while IFS='|' read -r name _; do
    case "$name" in '#'*|'') continue ;; esac
    echo "clip $name $(shasum -a 256 "$work/$name.wav" | cut -d' ' -f1)"
    # Lines of text only, not the cards.
    grep -v ' s  card: ' "$work/$name.txt" | sed -E 's/^ *([0-9.]+) s  /\1 /'
  done < "$here/clips.txt"
} > "$work/openiv.txt"
cp "$work/openiv.txt" "$here/openiv.txt"
