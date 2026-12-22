//! Names the code that makes the pictures.
//!
//! Baked rooms are kept on disk, and one made by different code is not the
//! room this code would make. So everything under `src/render` and
//! `src/scene` is boiled down to one number, and that goes into the name of
//! every file kept: see `render/cache.rs`.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut hash = 0xcbf29ce484222325u64;
    for dir in ["src/render", "src/scene"] {
        println!("cargo:rerun-if-changed={dir}");
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).expect(dir).flatten().map(|e| e.path()).collect();
        files.sort();
        for file in files {
            for byte in std::fs::read(&file).expect("a source file") {
                hash = (hash ^ byte as u64).wrapping_mul(0x100000001b3);
            }
        }
    }
    println!("cargo:rustc-env=SPINDLE_SOURCES={hash:016x}");
}
