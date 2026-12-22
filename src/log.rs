//! One place for everything the app has to say.

pub fn warn(message: &str) {
    eprintln!("spindle: warning: {message}");
}
