//! Creates the key shared by the keyboard and its dongles.

use std::fs::OpenOptions;
use std::io::Write;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("the path of the key file is missing");
    let mut key = [0; 16];
    getrandom::getrandom(&mut key).expect("the system has no random numbers");
    let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();

    // Never replaces a key, the dongles that use it would stop working.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap_or_else(|error| panic!("can't create {path}: {error}"));
    writeln!(file, "{hex}").unwrap_or_else(|error| panic!("can't write {path}: {error}"));
    println!("Created {path}. Keep it secret and use it for the keyboard and all its dongles.");
}
