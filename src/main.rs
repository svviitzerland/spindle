// Without the app, everything only the app calls is unused by design.
#![cfg_attr(not(feature = "app"), allow(dead_code))]
// Measurements in metres now and then land near 1/π. They are not 1/π.
#![allow(clippy::approx_constant)]

#[cfg(feature = "app")]
mod app;
mod cli;
mod log;
mod render;
mod scene;
mod support;

#[global_allocator]
static MEMORY: support::blocks::Blocks = support::blocks::Blocks;

fn main() {
    // `spindle render`, `spindle icon` and friends finish here without ever
    // touching the window server. Anything else is the app itself.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(status) = cli::run(&args) {
        std::process::exit(status);
    }
    #[cfg(feature = "app")]
    app::run();
    #[cfg(not(feature = "app"))]
    eprintln!("spindle: built without the app; try: spindle --help");
}
