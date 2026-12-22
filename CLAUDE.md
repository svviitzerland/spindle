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

The room does not move, so it is traced once, without its tonearm
(`render/pt.wgsl`), and kept on disk (`render/cache.rs`). The tracer keeps
what is sharp (direct light, gloss) apart from the light that has bounced
off matte surfaces, which is smooth but noisy; `Gpu::resolve` cleans the
second with an edge-stopping wavelet filter (`fs_atrous` in
`render/comp.wgsl`), guided by a cheap pass of first-surface normals and
distances, and folds everything into three HDR layers — the picture, the
light falling on album art, and where that art is. Each frame is then one
cheap pass (`fs` in `comp.wgsl`) that lays the art in, turns the label, and
tone maps.

The tonearm does move. It is traced in a few places (`arm::places`), called
keys: what it looks like there (`fs_own`) and what it does to the light on
everything round it (`fs_shade`, light with the arm over light without).
Anywhere else, `arm.wgsl` draws it from the two nearest keys, each point of
it taking its light from where that point was in them, and carries its
shadow round with it.

Finding what a ray runs into is the GPU's own job where it has the hardware
(`query.wgsl`, M3 and later) and ours where it has not (`walk.wgsl`, over
the trees `bvh.rs` builds). Everything else is shared, and the two have to
give the same picture.

Paths are traced in many small passes (`Quality`, 4 a pixel each): the GPU
traces far more per second that way than in a few large ones.

In the app, rooms are baked on a thread of their own (`app/darkroom.rs`):
it is told which rooms are wanted, in order of need, and hands over whatever
becomes fit to be seen. The main thread only draws. It draws the whole
picture when something in it has changed, a small pane over the record while
that is all that moves, and nothing at all when nothing does. In Low Power
Mode it does the same at half the rate, and nothing is baked ahead.

## Where things live

- `src/scene/presets.rs` — the scenes and their palettes. Add one to `all` and
  it appears in the menu, the settings pane and `--scene` with no other change.
- `src/scene/mod.rs` — the shape of a scene, and `build`, which turns one into
  geometry, materials and lights: the room, the window, the desk.
- `src/scene/mats.rs` — the material library. Surfaces are procedural in the
  tracer by `kind` (wood, plaster, vinyl, felt…); never a flat colour.
- `src/scene/deck.rs` — the turntable, in real metres.
- `src/scene/props.rs` — what else is on the desk.
- `src/render/` — `mesh.rs` the mesh kit, `trace.rs` the tracer's pipelines
  and the scene on the GPU, `bake.rs` the passes a bake is made of, `arm.rs`
  the tonearm, `gpu.rs` the cleaning and the compositor, `cache.rs` the disk.
- `src/app/mod.rs` — the app loop; `darkroom.rs` bakes; `wall.rs` is one
  display's window and what hangs in it; `cue.rs` moves the tonearm;
  `nowplaying.rs` talks to Music and Spotify; `ui.rs` is the menu and settings;
  `thumbs.rs` draws the scene pictures the settings window shows.
- `src/support/blocks.rs` — the allocator: big blocks go straight back to the
  system, or a finished bake would leave the app twice its size.
- `build.rs` — boils the code that makes the pictures down to one number, for
  the cache.

Tuning hooks: `SPINDLE_EXPOSURE=<stops>`, `SPINDLE_STATS=1` (in the app: how
long each stage of a room took), `SPINDLE_QUALITY=<passes>x<paths>` and
`SPINDLE_SOFTWARE=1`, which does without ray tracing hardware. Bake good
values into the preset afterwards. `scripts/noise.py ref.png a.png` measures a
render against a reference; use it before and after touching the tracer or the
cleaning.

Traps worth knowing before you touch lighting:

- **Lights are physical and the room is closed.** Daylight comes in through a
  real window in a side wall; block the window and the room goes dark. Raising
  a light's radiance is rarely the fix — exposure (`Look::exposure`) usually is.
- **A lamp lights the room through its shade** by way of shadow rays that pass
  through `sheer` materials. Any other thin, bright thing in front of a small
  light will be a field of fireflies.
- **Anything that changes the picture changes the cache key.** `cache::key`
  hashes the scene's recipe, the pressing and the size; `build.rs` adds every
  file under `src/render` and `src/scene`. A picture that depends on code or
  data anywhere else needs that added there.
- **The arm is drawn only as far as `Built::arm_reach` says.** That is the
  arm and where the sun throws its shadow (`shadows` in `scene/mod.rs`); a
  lamp's shadow is not followed. `nothing_beyond_its_reach_depends_on_the_arm`
  in `render/bake.rs` checks it for the overhead scene.
- **Try both tracers.** `walk` is written out in full wherever it is called,
  and Metal's compiler crashes on a shader with too many copies of it, which
  a Mac with ray tracing hardware never notices. `cargo test` runs both, and
  `SPINDLE_SOFTWARE=1 cargo test` runs everything without the hardware.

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
