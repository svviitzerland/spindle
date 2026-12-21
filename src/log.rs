//! One place for everything the app has to say.

pub fn info(message: &str) {
    eprintln!("spindle: {message}");
}

pub fn warn(message: &str) {
    eprintln!("spindle: warning: {message}");
}
