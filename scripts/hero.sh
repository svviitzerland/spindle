#!/usr/bin/env bash
# Record the desktop with Spindle running and turn it into docs/hero.gif,
# or into a video when OUT ends in .mp4.
#
# The gif is for the README, where nothing else plays: it is small, and it
# shows. A gif has 256 colours and here ten frames a second, so anywhere
# that takes a video should be given the video instead: full colour, sharp,
# smooth, and a fraction of the size.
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
#   OUT=docs/hero.gif where it goes; a name ending in .mp4 makes a video
#   WIDTH=720         width in pixels (default 720 for a gif, 1920 for a video)
#   FPS=10            frames a second (default 10 for a gif, 30 for a video)
#   KEEP=1            keep the recording itself, beside the result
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
OUT="${OUT:-$ROOT/docs/hero.gif}"
case "$OUT" in
  *.mp4) WIDTH="${WIDTH:-1920}"; FPS="${FPS:-30}" ;;
  *.gif) WIDTH="${WIDTH:-720}";  FPS="${FPS:-10}" ;;
  *) echo "error: OUT must end in .gif or .mp4" >&2; exit 1 ;;
esac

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

mkdir -p "$(dirname "$OUT")"
if [[ "$OUT" == *.mp4 ]]; then
  # H.264 at a quality nobody will see through, in the pixel format every
  # player and every upload form accepts, with the index at the front so it
  # starts playing before it has finished arriving. No sound: the recording
  # has none, and the music is not ours to post.
  ffmpeg -v error -y -ss "$SKIP" -i "$MOVIE" \
    -vf "fps=$FPS,scale=$WIDTH:-2:flags=lanczos" \
    -c:v libx264 -preset slow -crf 17 -pix_fmt yuv420p -movflags +faststart -an "$OUT"
else
  # Two passes: one to choose the 256 colours this particular room needs,
  # one to draw with them.
  #
  # The room has film grain that changes every frame, and a gif stores every
  # pixel that changed: left alone, half a minute comes to sixty megabytes.
  # So the grain is smoothed away over time first, and nothing is dithered,
  # which leaves the still parts of the room truly still and costs a sixth
  # as much.
  SCALE="hqdn3d=4:4:12:12,fps=$FPS,scale=$WIDTH:-2:flags=lanczos"
  ffmpeg -v error -y -ss "$SKIP" -i "$MOVIE" -vf "$SCALE,palettegen=stats_mode=diff" "$WORK/palette.png"
  ffmpeg -v error -y -ss "$SKIP" -i "$MOVIE" -i "$WORK/palette.png" \
    -lavfi "$SCALE [x]; [x][1:v] paletteuse=dither=none:diff_mode=rectangle" \
    -loop 0 "$OUT"
fi

if [[ -n "${KEEP:-}" ]]; then cp "$MOVIE" "${OUT%.*}.mov"; fi
echo "wrote $OUT ($(du -h "$OUT" | cut -f1 | tr -d ' '))"
echo "Look at it before you share it: everything on your desktop and menu bar is in it."
