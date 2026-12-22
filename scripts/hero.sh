#!/usr/bin/env bash
# Record the desktop with Spindle running and turn it into docs/hero.gif.
#
# A render of the room does not say where the room is. A recording of the
# real desktop does: the menu bar, the Dock and the icons are all in it.
#
# The start of the recording is thrown away. That is the time to press play
# and get out of the way: by the time the gif begins the cover is on the
# deck, the arm is across and the record is already turning.
#
#   DURATION=40       seconds to record (default 40)
#   SKIP=10           seconds cut from the start of the recording (default 10):
#                     start the music inside them
#   COUNTDOWN=5       time to clear the desktop before recording (default 5)
#   PLAY=music        press play for you as the recording starts:
#                     music | spotify (default: you do it)
#   DISPLAY_INDEX=1   which display to record; 1 is the main one
#   WIDTH=720         width of the gif in pixels
#   FPS=10            frames a second
#   OUT=docs/hero.gif where the gif goes
#   KEEP=1            keep the recording itself, beside the gif
#
# The terminal this runs in needs Screen Recording permission (System
# Settings › Privacy & Security). With PLAY set it also needs permission to
# control the music app, which macOS asks for the first time.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LENGTH="${DURATION:-40}"
SKIP="${SKIP:-10}"
COUNTDOWN="${COUNTDOWN:-5}"
PLAY="${PLAY:-}"
DISPLAY_INDEX="${DISPLAY_INDEX:-1}"
WIDTH="${WIDTH:-720}"
FPS="${FPS:-10}"
OUT="${OUT:-$ROOT/docs/hero.gif}"

if ! awk "BEGIN { exit !($SKIP >= 0 && $SKIP < $LENGTH) }"; then
  echo "error: SKIP must be shorter than DURATION" >&2; exit 1
fi

command -v ffmpeg >/dev/null || { echo "error: ffmpeg not found — brew install ffmpeg" >&2; exit 1; }
pgrep -x spindle >/dev/null || { echo "error: Spindle is not running — make run" >&2; exit 1; }

case "$PLAY" in
  "")      APP_ID="" ;;
  music)   APP_ID="com.apple.Music" ;;
  spotify) APP_ID="com.spotify.client" ;;
  *) echo "error: PLAY must be music or spotify" >&2; exit 1 ;;
esac

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
MOVIE="$WORK/hero.mov"

if [[ -n "$APP_ID" ]]; then
  echo "Recording ${LENGTH}s; the first ${SKIP}s are cut. Clear the desktop; play starts by itself."
else
  echo "Recording ${LENGTH}s; the first ${SKIP}s are cut. Press play as soon as it starts, then clear the desktop."
fi
for ((i = COUNTDOWN; i > 0; i--)); do printf '\r  starting in %d ' "$i"; sleep 1; done
printf '\r  recording…        \n'

if [[ -n "$APP_ID" ]]; then
  # Inside the part that is cut, so the gif opens with the music on.
  (sleep 1; osascript -e "tell application id \"$APP_ID\" to play" >/dev/null 2>&1 || true) &
fi
screencapture -v -x -C -D "$DISPLAY_INDEX" -V "$LENGTH" "$MOVIE" </dev/null >/dev/null
[[ -s "$MOVIE" ]] || { echo "error: nothing was recorded — does this terminal have Screen Recording permission?" >&2; exit 1; }

# Two passes: one to choose the 256 colours this particular room needs, one
# to draw with them.
#
# The room has film grain that changes every frame, and a gif stores every
# pixel that changed: left alone, half a minute comes to sixty megabytes.
# So the grain is smoothed away over time first, and nothing is dithered,
# which leaves the still parts of the room truly still and costs a sixth as
# much.
SCALE="hqdn3d=4:4:12:12,fps=$FPS,scale=$WIDTH:-2:flags=lanczos"
mkdir -p "$(dirname "$OUT")"
ffmpeg -v error -y -ss "$SKIP" -i "$MOVIE" -vf "$SCALE,palettegen=stats_mode=diff" "$WORK/palette.png"
ffmpeg -v error -y -ss "$SKIP" -i "$MOVIE" -i "$WORK/palette.png" \
  -lavfi "$SCALE [x]; [x][1:v] paletteuse=dither=none:diff_mode=rectangle" \
  -loop 0 "$OUT"

if [[ -n "${KEEP:-}" ]]; then cp "$MOVIE" "${OUT%.gif}.mov"; fi
echo "wrote $OUT ($(du -h "$OUT" | cut -f1 | tr -d ' '))"
echo "Look at it before you commit: everything on your desktop and menu bar is in it."
