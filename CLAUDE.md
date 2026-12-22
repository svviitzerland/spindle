# Spindle — notes for Claude

A macOS menu-bar app that renders a 3-D turntable as the desktop wallpaper and
shows the cover of whatever is playing in Music or Spotify.

Rust, built with cargo. AppKit is reached through `objc2`; the picture is
path traced on the GPU with `wgpu` (Metal) and WGSL.

## Commands

```sh
make run      # build, assemble dist/Spindle.app, relaunch
make test     # cargo test + cargo clippy
make check    # build + CLI + bundle + codesign verify; CI runs both
make hero     # record the desktop into docs/hero.gif (scripts/hero.sh)
make dmg      # package a disk image
make stop     # quit a running copy
```

Render a frame instead of taking over the desktop — this is the fastest way to
see a scene change:

```sh
target/release/spindle render --scene daylight --size 1100x619 --quality preview --out /tmp/a.png
```

Scene ids: `daylight`, `gallery`, `sage`, `clay`, `conservatory`, `dusk`,
`lamplight`, `overhead`.

Palettes can only be judged against each other, so render them all at once:

```sh
target/release/spindle contact --quality preview --out /tmp/sheet.png
```

`cargo build --no-default-features` leaves out the app and builds only the
command-line renderer, which is all a scene change needs.

## How a frame is made

The room does not move, so it is traced once (`render/pt.wgsl`) and kept on
disk (`render/cache.rs`). The tracer keeps what is sharp (direct light,
gloss) apart from the light that has bounced off matte surfaces, which is
smooth but noisy; `Gpu::resolve` cleans the second with an edge-stopping
wavelet filter (`fs_atrous` in `render/comp.wgsl`), guided by a cheap pass
of first-surface normals and distances, and folds everything into three HDR
layers — the picture, the light falling on album art, and where that art
is. Each frame is then one cheap pass (`fs` in `comp.wgsl`) that lays the
art in, turns the label, and tone maps. The tonearm is a separate BVH
placed by a matrix, so moving it re-bakes only the part of the frame it can
reach.

Paths are traced in many small passes (`Quality`, 4 a pixel each): the GPU
traces far more per second that way than in a few large ones.

## Where things live

- `src/scene/presets.rs` — the scenes and their palettes. Add one to `all` and
  it appears in the menu, the settings pane and `--scene` with no other change.
- `src/scene/mod.rs` — the shape of a scene, and `build`, which turns one into
  geometry, materials and lights: the room, the window, the desk.
- `src/scene/mats.rs` — the material library. Surfaces are procedural in the
  tracer by `kind` (wood, plaster, vinyl, felt…); never a flat colour.
- `src/scene/deck.rs` — the turntable, in real metres.
- `src/scene/props.rs` — what else is on the desk.
- `src/render/` — mesh kit, BVH, the tracer, the bake scheduler, the compositor.
- `src/app/mod.rs` — the app loop; `wall.rs` is one display's window and bake;
  `nowplaying.rs` talks to Music and Spotify; `ui.rs` is the menu and settings;
  `thumbs.rs` draws the scene pictures the settings window shows.

Tuning hooks: `SPINDLE_EXPOSURE=<stops>`, `SPINDLE_STATS=1` and
`SPINDLE_QUALITY=<passes>x<paths>`. Bake good values into the preset
afterwards. `scripts/noise.py ref.png a.png` measures a render against a
reference; use it before and after touching the tracer or the cleaning.

Traps worth knowing before you touch lighting:

- **Lights are physical and the room is closed.** Daylight comes in through a
  real window in a side wall; block the window and the room goes dark. Raising
  a light's radiance is rarely the fix — exposure (`Look::exposure`) usually is.
- **A lamp lights the room through its shade** by way of shadow rays that pass
  through `sheer` materials. Any other thin, bright thing in front of a small
  light will be a field of fireflies.
- **Anything that changes the picture changes the cache key** (`cache::key`
  hashes geometry, normals, UVs, materials, lights, camera and the source of
  both shaders). If you add an input to the picture, add it there.
- **The arm's patch is only as big as `Built::arm_reach` says.** That is the
  arm and where the sun throws its shadow (`shadows` in `scene/mod.rs`); a
  lamp's shadow is not followed. `a_patch_matches_a_whole_bake` in
  `render/bake.rs` checks, for the overhead scene, that nothing outside the
  patch depends on the arm.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org). Keep the
subject imperative and under ~72 characters.

```
<type>(<scope>): <subject>
```

Types: `feat`, `fix`, `perf`, `refactor`, `docs`, `style`, `test`, `build`,
`ci`, `chore`.

Scope is the area touched — `scene`, `deck`, `materials`, `wallpaper`,
`nowplaying`, `settings`, `cli`, `icon`, `release`.

```
feat(scene): add the overhead camera preset
fix(nowplaying): stop launching Spotify when it is closed
perf(textures): cache generated normal maps between rebuilds
docs: explain the area-light intensity scale
```

Breaking changes get a `!` before the colon and a `BREAKING CHANGE:` footer.

## Branches and releases

Two branches. `dev` is where work lands: branch from it, merge back into it.
`main` is what has been released, and only moves when `dev` is merged into
it for a release.

To release: set `version` in `Cargo.toml` on `dev` (`cargo build` carries it
into `Cargo.lock`), merge `dev` into `main`, and tag that commit `vX.Y.Z`.
The tag triggers `.github/workflows/release.yml`, which builds, signs and
publishes the disk image.
