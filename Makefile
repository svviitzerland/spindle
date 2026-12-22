# Spindle — a turntable on your desktop.

CONFIG ?= release
APP    := dist/Spindle.app
BIN    := target/$(CONFIG)/spindle
CARGO  := cargo build $(if $(filter release,$(CONFIG)),--release,)

# The oldest macOS the app promises to run on; keep in step with Info.plist.
export MACOSX_DEPLOYMENT_TARGET ?= 13.0

.PHONY: all build universal app dmg run stop render contact icon hero video test check clean

all: app

## Build the executable for this machine.
build:
	$(CARGO)

## Build for Apple Silicon and Intel in one binary. Used by releases.
universal:
	rustup target add aarch64-apple-darwin x86_64-apple-darwin
	$(CARGO) --target aarch64-apple-darwin --target x86_64-apple-darwin
	mkdir -p target/universal/$(CONFIG)
	lipo -create -output target/universal/$(CONFIG)/spindle \
		target/aarch64-apple-darwin/$(CONFIG)/spindle \
		target/x86_64-apple-darwin/$(CONFIG)/spindle

## Assemble dist/Spindle.app. Pass VERSION=1.2.3 to stamp the Info.plist.
app: build
	CONFIG=$(CONFIG) ./scripts/bundle.sh

## Rebuild, replace any running copy, and launch.
run: stop app
	open $(APP)

## Quit a running Spindle without touching the build.
stop:
	-@pkill -x spindle 2>/dev/null || true

## Package the app as a disk image.
dmg: app
	./scripts/dmg.sh

## Render one frame to a PNG you can set as a static wallpaper.
##   make render SCENE=lamplight SIZE=3840x2160 OUT=~/Desktop/spindle.png
SCENE ?= daylight
SIZE  ?= 2560x1440
OUT   ?= dist/spindle-$(SCENE).png
render: build
	$(BIN) render --scene $(SCENE) --size $(SIZE) --out $(OUT)

## Every scene on one sheet: the only fair way to judge a palette.
contact: build
	$(BIN) contact --out dist/contact.png

icon: build
	$(BIN) icon --out dist/icon

## Record the desktop and turn it into the README's docs/hero.gif.
##   make hero DURATION=40 SKIP=10 PLAY=music
hero:
	./scripts/hero.sh

## The same recording as a sharp video, for anywhere that takes one.
##   make video DURATION=40 SKIP=10 PLAY=spotify
video:
	OUT=dist/spindle.mp4 ./scripts/hero.sh

## Unit tests and lints.
test:
	cargo test
	cargo clippy --all-targets

## What CI runs: build, exercise the CLI, assemble and verify the bundle.
check: build
	$(BIN) --help > /dev/null
	$(BIN) scenes
	$(MAKE) app
	codesign --verify --strict $(APP)

clean:
	cargo clean
	rm -rf dist
