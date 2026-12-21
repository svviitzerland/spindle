#[cfg(feature = "app")]
mod app;
mod cli;
mod log;
mod render;
mod scene;
mod support;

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
