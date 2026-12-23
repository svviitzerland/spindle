<div align="center">

<img src="docs/icon.png" width="128" alt="Spindle">

# Spindle

**A turntable for your Mac desktop.**

Play something in Music or Spotify and its cover drops onto the record.<br>
The platter turns while the track plays. Pause, and the arm goes home.

[Download](../../releases) · [Scenes](#scenes) · [How it works](#how-it-works) · [Build it](#build-from-source)

[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/spindle/)

<img src="docs/hero.gif" alt="Spindle on the desktop: a record turning in morning light, with the song and its lyrics on the wall">

</div>

## Why

A wallpaper is the thing you look at most and notice least. Spindle makes it
a small room with a record playing in it: real sunlight through a real
window, your album on the platter, the words of the song on the wall.

It lives in the menu bar, stays behind your icons, and costs almost nothing
while it runs.

## What you get

| | |
| --- | --- |
| **Your music, on the deck** | The cover becomes the sleeve and the label. The last record you played joins the stack beside it. |
| **A tonearm that plays** | It lifts, swings over and settles into the groove, then follows it for as long as the side lasts. Pause, and it goes back to its rest. |
| **Light that behaves** | Every room is path traced: bounced light, soft shadows, a real lens with real blur. No flat shading, no fake glow. |
| **Eight rooms** | From a bright morning to one lamp at midnight. Or let it follow the clock and change through the day. |
| **Coloured pressings** | Black, clear, ruby, sea glass, bone, ember. Add your own with a small JSON file. |
| **Lyrics on the wall** | In time with the song, set on the calmest part of the wall, in a colour that reads against it. |
| **Lock screen to match** | The same room, the same record, when you lock the Mac. |
| **Quiet** | No Dock icon, no window. A menu bar item and a settings pane. |

## Scenes

<table>
<tr>
<td width="50%"><img src="docs/scenes/daylight.jpg" alt="Daylight"><br><b>Daylight</b><br>Morning, and the window is doing most of the work.</td>
<td width="50%"><img src="docs/scenes/gallery.jpg" alt="Gallery"><br><b>Gallery</b><br>A white room, a wooden desk, the blinds half open.</td>
</tr>
<tr>
<td><img src="docs/scenes/sage.jpg" alt="Sage"><br><b>Sage</b><br>Green walls, pale oak, and a quiet afternoon.</td>
<td><img src="docs/scenes/clay.jpg" alt="Clay"><br><b>Clay</b><br>Terracotta plaster, low sun, one plant for balance.</td>
</tr>
<tr>
<td><img src="docs/scenes/conservatory.jpg" alt="Conservatory"><br><b>Conservatory</b><br>White walls, light oak, and more plants than sense.</td>
<td><img src="docs/scenes/dusk.jpg" alt="Dusk"><br><b>Dusk</b><br>Blue outside, warm inside, the last side of the night.</td>
</tr>
<tr>
<td><img src="docs/scenes/lamplight.jpg" alt="Lamplight"><br><b>Lamplight</b><br>One lamp, side two, nobody else awake.</td>
<td><img src="docs/scenes/overhead.jpg" alt="Overhead"><br><b>Overhead</b><br>Straight down on the deck, nothing else in the frame.</td>
</tr>
</table>

## Install

Download the latest `.dmg` from [Releases](../../releases), open it, and drag
Spindle to your Applications folder. It needs macOS 13 or later.

The first time it runs, macOS asks whether Spindle may control Music or
Spotify. That is how it reads the track and the cover. Allow it, and your
album shows up on the deck.

The first time you open a scene it appears within a few seconds and sharpens
in place. On an M5 that takes about twenty seconds; it is slower on a Mac
without ray tracing hardware, which came with the M3. After that the scene is
kept on disk and appears at once, and while the Mac is plugged in the others
are got ready too.

## Privacy

Spindle reads the track and its cover from Music and Spotify on your Mac.
Music hands the cover over directly. Spotify gives an address for it instead,
so that one picture is downloaded from Spotify, over https, exactly as the
Spotify app itself does.

Nothing about you or what you play is sent anywhere unless you turn on
**Look lyrics up online**. That sends the track name, artist, album and
length to `lrclib.net` so it can find the words. It is off until you switch
it on.

Lyrics are marked experimental: whether a track has any, and whether the
lines are timed, depends entirely on what the database holds for it.

## How it works

Spindle is written in Rust. The room is drawn by a small path tracer that
runs on the GPU through `wgpu` and Metal.

1. **Bake.** The room does not move, so it is traced once, by the GPU's ray
   tracing hardware where there is some. Light that has bounced around a
   room is the noisy part of a traced picture and has nothing sharp in it,
   so it is gathered on its own and smoothed by a filter that stops at every
   edge. What is kept is three layers: the picture, the light falling on the
   album art, and where that art is.
2. **Keep.** The finished layers go to `~/Library/Caches/Spindle`, so the same
   room on the same display never has to be traced twice.
3. **Develop.** Each frame is one cheap pass that lays your cover into the
   picture, turns the label, and tone maps the result. While a record plays
   that is all that runs, and only over the record. When nothing moves,
   nothing runs.

The tonearm does move, so it is traced separately, in eight places from its
rest to the end of a side. Anywhere between them it is drawn from the two
nearest, light, shadow and all, which costs next to nothing where tracing it
again would take seconds.

## Build from source

You need macOS 13 or later, the Xcode Command Line Tools
(`xcode-select --install`) and [Rust](https://rustup.rs).

```sh
git clone https://github.com/svviitzerland/spindle.git
cd spindle
make run
```

`make run` builds the app and launches it. `make stop` quits it.

The same binary renders stills, which is the quickest way to try a scene or
make a wallpaper for another machine:

```sh
target/release/spindle render --scene lamplight --size 3840x2160 --out ~/Desktop/lamplight.png
target/release/spindle contact --out ~/Desktop/every-scene.png
target/release/spindle scenes
```

`make test` runs the unit tests and the lints.

To record the picture at the top of this page from a real desktop, start
Spindle and run `make hero`: it counts down while you clear
the desktop and records forty seconds. Press play straight away: the first
ten seconds are dropped, so the gif opens with the record already turning.
It writes `docs/hero.gif`. `make hero PLAY=music` presses play for you, and
`make video` makes the same recording as an mp4, for anywhere that takes one.

The original Swift and SceneKit version is kept on the
[`swift`](../../tree/swift) branch.

## License

MIT. See [LICENSE](LICENSE).
